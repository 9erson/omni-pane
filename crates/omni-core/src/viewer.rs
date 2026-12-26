use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read, path::Path};

pub const MIN_ZOOM: f64 = 0.1;
pub const MAX_ZOOM: f64 = 8.0;
pub const ZOOM_STEP: f64 = 1.25;

/// Convert a scroll-wheel delta (lines or pixels) into a multiplicative zoom
/// factor for `Cmd`/`Ctrl` + wheel zoom, returning `None` for negligible or
/// non-finite deltas.
pub fn zoom_factor_from_scroll(is_lines: bool, dy: f64) -> Option<f64> {
    if !dy.is_finite() {
        return None;
    }
    if is_lines {
        if dy.abs() < 1e-4 {
            return None;
        }
        Some(1.15_f64.powf(dy))
    } else {
        if dy.abs() < 0.05 {
            return None;
        }
        Some((dy * 0.01).exp())
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViewerKind {
    Image,
    Pdf,
    Sheet,
    Audio,
    Doc,
    Markdown,
    Html,
    Json,
    Video,
    Model3d,
    Epub,
    Font,
    Slides,
    /// Engraved MusicXML (#667).
    Score,
    /// Two PDFs side by side (#599); the tab's path is document A.
    Compare,
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoomState {
    /// `None` means shrink-to-fit (never upscaling past 100%).
    /// `Some(scale)` means an explicit zoom factor clamped to `MIN_ZOOM..=MAX_ZOOM`.
    pub scale: Option<f64>,
    /// While `scale` is `None`, fit the whole page into the viewport (width and
    /// height) instead of just the width. Absent in legacy persisted sessions,
    /// where `#[serde(default)]` restores the previous Fit Width behavior.
    pub fit_page: bool,
    pub pan_x: f64,
    pub pan_y: f64,
}

impl Default for ZoomState {
    fn default() -> Self {
        Self {
            scale: None,
            fit_page: false,
            pan_x: 0.0,
            pan_y: 0.0,
        }
    }
}

impl ZoomState {
    pub fn clamp_scale(scale: f64) -> f64 {
        if !scale.is_finite() {
            return 1.0;
        }
        scale.clamp(MIN_ZOOM, MAX_ZOOM)
    }

    pub fn is_fit(&self) -> bool {
        self.scale.is_none()
    }

    /// `true` while the Fit Page zoom mode is active: shrink-to-fit that fits
    /// the whole page (width and height) inside the viewport.
    pub fn is_fit_page(&self) -> bool {
        self.scale.is_none() && self.fit_page
    }

    pub fn is_valid(&self) -> bool {
        self.pan_x.is_finite()
            && self.pan_y.is_finite()
            && self
                .scale
                .is_none_or(|s| s.is_finite() && (MIN_ZOOM..=MAX_ZOOM).contains(&s))
    }

    /// Shrink-to-fit scale factor, never upscaling past 1.0 (100%).
    pub fn fit_scale(image_w: f64, image_h: f64, view_w: f64, view_h: f64) -> f64 {
        if image_w <= 0.0
            || image_h <= 0.0
            || view_w <= 0.0
            || view_h <= 0.0
            || !image_w.is_finite()
            || !image_h.is_finite()
            || !view_w.is_finite()
            || !view_h.is_finite()
        {
            return 1.0;
        }
        (view_w / image_w).min(view_h / image_h).min(1.0)
    }

    pub fn effective_scale(&self, image_w: f64, image_h: f64, view_w: f64, view_h: f64) -> f64 {
        match self.scale {
            Some(scale) => Self::clamp_scale(scale),
            None => Self::fit_scale(image_w, image_h, view_w, view_h),
        }
    }

    /// Shrink-to-fit-width scale factor (used by continuous-scroll PDF pages),
    /// never upscaling past 1.0 (100%).
    pub fn fit_width_scale(content_w: f64, view_w: f64) -> f64 {
        if content_w <= 0.0 || view_w <= 0.0 || !content_w.is_finite() || !view_w.is_finite() {
            return 1.0;
        }
        (view_w / content_w).min(1.0)
    }

    pub fn effective_width_scale(&self, content_w: f64, view_w: f64) -> f64 {
        match self.scale {
            Some(scale) => Self::clamp_scale(scale),
            None => Self::fit_width_scale(content_w, view_w),
        }
    }

    /// Displayed `(x, y, width, height)` in viewport coordinates.
    pub fn displayed_rect(
        &self,
        image_w: f64,
        image_h: f64,
        view_w: f64,
        view_h: f64,
    ) -> (f64, f64, f64, f64) {
        let scale = self.effective_scale(image_w, image_h, view_w, view_h);
        let width = (image_w * scale).max(0.0);
        let height = (image_h * scale).max(0.0);
        let x = view_w * 0.5 + self.pan_x - width * 0.5;
        let y = view_h * 0.5 + self.pan_y - height * 0.5;
        (x, y, width, height)
    }

    pub fn reset_fit(&mut self) {
        *self = Self::default();
    }

    pub fn set_actual_size(&mut self) {
        self.scale = Some(1.0);
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    /// Enter the persisted Fit Page zoom mode (clears any explicit scale).
    pub fn set_fit_page(&mut self) {
        self.scale = None;
        self.fit_page = true;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
    }

    pub fn set_scale(&mut self, scale: f64) {
        self.scale = Some(Self::clamp_scale(scale));
    }

    pub fn zoom_in(&mut self, current_effective: f64) {
        let base = if current_effective.is_finite() && current_effective > 0.0 {
            current_effective
        } else {
            1.0
        };
        let next = Self::clamp_scale(base * ZOOM_STEP);
        let ratio = next / base;
        self.scale = Some(next);
        self.pan_x *= ratio;
        self.pan_y *= ratio;
    }

    pub fn zoom_out(&mut self, current_effective: f64) {
        let base = if current_effective.is_finite() && current_effective > 0.0 {
            current_effective
        } else {
            1.0
        };
        let next = Self::clamp_scale(base / ZOOM_STEP);
        let ratio = next / base;
        self.scale = Some(next);
        self.pan_x *= ratio;
        self.pan_y *= ratio;
    }

    /// Apply a continuous multiplicative zoom `factor` around the viewport
    /// center, starting from `current_effective` so pinching from shrink-to-fit
    /// never jumps. Non-finite, non-positive, and negligible factors are no-ops.
    pub fn zoom_by_factor(&mut self, current_effective: f64, factor: f64) {
        if !factor.is_finite() || factor <= 0.0 || (factor - 1.0).abs() < 1e-4 {
            return;
        }
        let base = if current_effective.is_finite() && current_effective > 0.0 {
            current_effective
        } else {
            1.0
        };
        let next = Self::clamp_scale(base * factor);
        let ratio = next / base;
        self.scale = Some(next);
        self.pan_x *= ratio;
        self.pan_y *= ratio;
    }

    /// Zoom by `factor` keeping the image point beneath `(cursor_x, cursor_y)`
    /// (in viewport-local coordinates) stationary.
    pub fn zoom_around(
        &mut self,
        factor: f64,
        cursor_x: f64,
        cursor_y: f64,
        image_w: f64,
        image_h: f64,
        view_w: f64,
        view_h: f64,
    ) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let s0 = self
            .effective_scale(image_w, image_h, view_w, view_h)
            .max(1e-6);
        let s1 = Self::clamp_scale(s0 * factor);
        let cx = view_w * 0.5;
        let cy = view_h * 0.5;
        let rel_x = cursor_x - cx;
        let rel_y = cursor_y - cy;
        let ratio = s1 / s0;
        self.scale = Some(s1);
        self.pan_x = rel_x - (rel_x - self.pan_x) * ratio;
        self.pan_y = rel_y - (rel_y - self.pan_y) * ratio;
        self.clamp_pan(image_w, image_h, view_w, view_h);
    }

    /// Zoom so the `rect` (image pixels, `(x, y, width, height)`) fills the
    /// viewport, its own center landing on the viewport's center, panned
    /// and clamped like any zoom (#449 Zoom to Selection). Degenerate
    /// rects leave the state untouched.
    pub fn zoom_to_rect(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        image_w: f64,
        image_h: f64,
        view_w: f64,
        view_h: f64,
    ) {
        if width <= 0.0 || height <= 0.0 || !width.is_finite() || !height.is_finite() {
            return;
        }
        let scale = Self::clamp_scale((view_w / width).min(view_h / height));
        self.scale = Some(scale);
        self.pan_x = (image_w * 0.5 - (x + width * 0.5)) * scale;
        self.pan_y = (image_h * 0.5 - (y + height * 0.5)) * scale;
        self.clamp_pan(image_w, image_h, view_w, view_h);
    }

    pub fn pan_by(
        &mut self,
        dx: f64,
        dy: f64,
        image_w: f64,
        image_h: f64,
        view_w: f64,
        view_h: f64,
    ) {
        if dx.is_finite() {
            self.pan_x += dx;
        }
        if dy.is_finite() {
            self.pan_y += dy;
        }
        self.clamp_pan(image_w, image_h, view_w, view_h);
    }

    pub fn clamp_pan(&mut self, image_w: f64, image_h: f64, view_w: f64, view_h: f64) {
        if image_w <= 0.0 || image_h <= 0.0 || view_w <= 0.0 || view_h <= 0.0 {
            return;
        }
        let scale = self.effective_scale(image_w, image_h, view_w, view_h);
        let dw = image_w * scale;
        let dh = image_h * scale;
        let max_x = ((dw - view_w) * 0.5).max(0.0);
        let max_y = ((dh - view_h) * 0.5).max(0.0);
        self.pan_x = self.pan_x.clamp(-max_x, max_x);
        self.pan_y = self.pan_y.clamp(-max_y, max_y);
    }
}

/// A reading position that survives reflow: the topmost visible block and
/// how far into it the view starts. Viewers clamp it to the loaded content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocPosition {
    #[serde(default)]
    pub block: u32,
    /// Thousandths of the block's height above the view.
    #[serde(default)]
    pub within: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum MediaState {
    Image {
        #[serde(default)]
        zoom: ZoomState,
        #[serde(default)]
        view: crate::image_view::ViewOrientation,
        /// The TIFF page or embedded representation on screen.
        #[serde(default)]
        page: usize,
        /// The paused animation frame; `None` while playing or still.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame: Option<usize>,
    },
    Pdf {
        #[serde(default)]
        zoom: ZoomState,
        #[serde(default)]
        page: u32,
        #[serde(default)]
        layout: crate::pdf_reading::PdfLayoutMode,
        /// Use Dark Appearance for PDF; display only.
        #[serde(default)]
        dark_appearance: bool,
        /// Show the document's logical page labels where it defines them.
        #[serde(default = "default_logical_pages")]
        logical_pages: bool,
        /// The user's personal bookmarks and their names.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        bookmarks: Vec<crate::pdf_reading::PdfBookmark>,
    },
    Sheet {
        /// Active sheet index; clamped to the workbook's sheet count when used.
        #[serde(default)]
        sheet: u32,
        #[serde(default)]
        zoom: ZoomState,
    },
    Audio {
        /// Last playback position; clamped to the decoded duration when the viewer loads.
        #[serde(default)]
        position_ms: u64,
        /// Playback rate; clamped to `MIN_AUDIO_SPEED..=MAX_AUDIO_SPEED` when used.
        #[serde(default = "default_audio_speed")]
        speed: f32,
    },
    /// Word and OpenDocument reading view.
    Doc {
        #[serde(default)]
        zoom: ZoomState,
        /// Where reading stopped; records from before #540 start at the top.
        #[serde(default)]
        position: DocPosition,
    },
    /// Markdown reading preview; nothing to persist yet.
    Markdown {},
    /// HTML document preview; like Markdown, nothing to persist — mode,
    /// scroll and cursor are runtime-only.
    Html {},
    /// JSON structure tree, opened only via the "Show JSON Tree" palette
    /// command; nothing to persist. `.json` files never classify as `Json`
    /// in `detect_kind` — the editor owns them.
    Json {},
    /// Interim video container tab (#407): deliberately nothing to persist —
    /// unlike [`MediaState::Audio`], no position or speed survives close,
    /// so reopening starts clean until native playback lands.
    Video {},
    /// First-class EPUB reading tab (#475): nothing persists in the session
    /// record — the per-book reading preferences and position live in the
    /// book's own sidecar (`omni_core::epub_prefs`), keyed by canonical
    /// path, so a restored tab re-derives exactly where reading stopped.
    Epub {},
    /// Read-only font specimen (#636).
    Font {},
    /// Read-only presentation (#634).
    Slides {},
    /// MusicXML score (#667), with the PDF viewer's reading state (#668).
    Score {
        #[serde(default)]
        zoom: ZoomState,
        #[serde(default)]
        page: u32,
        #[serde(default)]
        layout: crate::pdf_reading::PdfLayoutMode,
    },
    Model3d {
        #[serde(default)]
        camera: crate::model3d::CameraPreset,
        #[serde(default)]
        renderer: crate::model3d::Renderer,
        #[serde(default)]
        double_sided: bool,
    },
    /// A read-only comparison (#599) of the tab's PDF against `other`.
    Compare { other: std::path::PathBuf },
}

impl Default for MediaState {
    fn default() -> Self {
        Self::Image {
            zoom: ZoomState::default(),
            view: Default::default(),
            page: 0,
            frame: None,
        }
    }
}

fn default_logical_pages() -> bool {
    true
}

/// Serde default for `MediaState::Audio::speed` (a plain `#[serde(default)]`
/// would deserialize a missing field as `0.0`, which is not a valid rate).
fn default_audio_speed() -> f32 {
    1.0
}

/// Playback rates the transport cycles through, slowest first.
pub const AUDIO_SPEEDS: [f32; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
pub const MIN_AUDIO_SPEED: f32 = 0.5;
pub const MAX_AUDIO_SPEED: f32 = 2.0;

/// Returns the current speed clamped to a valid playback rate; invalid values
/// (NaN, out of range) fall back to 1×.
pub fn clamp_audio_speed(speed: f32) -> f32 {
    if speed.is_finite() && (MIN_AUDIO_SPEED..=MAX_AUDIO_SPEED).contains(&speed) {
        speed
    } else {
        1.0
    }
}

/// Next rate in `AUDIO_SPEEDS`, cycling from 2× back to 0.5×.
pub fn next_audio_speed(current: f32) -> f32 {
    let current = clamp_audio_speed(current);
    let index = AUDIO_SPEEDS.iter().position(|&s| s >= current).unwrap_or(0);
    AUDIO_SPEEDS[(index + 1) % AUDIO_SPEEDS.len()]
}

/// Formats milliseconds as `m:ss` (or `h:mm:ss` at or above one hour).
pub fn format_audio_time(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let seconds = total_seconds % 60;
    let minutes = (total_seconds / 60) % 60;
    let hours = total_seconds / 3600;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Clamps a stored playback position into the decoded duration.
pub fn clamp_audio_position(position_ms: u64, duration_ms: u64) -> u64 {
    if duration_ms == 0 {
        return 0;
    }
    position_ms.min(duration_ms)
}

impl MediaState {
    pub fn for_kind(kind: ViewerKind) -> Self {
        match kind {
            ViewerKind::Image => Self::Image {
                zoom: ZoomState::default(),
                view: Default::default(),
                page: 0,
                frame: None,
            },
            ViewerKind::Pdf => Self::Pdf {
                zoom: ZoomState::default(),
                page: 0,
                layout: Default::default(),
                dark_appearance: false,
                logical_pages: true,
                bookmarks: Vec::new(),
            },
            ViewerKind::Sheet => Self::Sheet {
                sheet: 0,
                zoom: ZoomState::default(),
            },
            ViewerKind::Audio => Self::Audio {
                position_ms: 0,
                speed: 1.0,
            },
            ViewerKind::Doc => Self::Doc {
                zoom: ZoomState::default(),
                position: DocPosition::default(),
            },
            ViewerKind::Markdown => Self::Markdown {},
            ViewerKind::Html => Self::Html {},
            ViewerKind::Json => Self::Json {},
            ViewerKind::Video => Self::Video {},
            ViewerKind::Model3d => Self::Model3d {
                camera: Default::default(),
                renderer: Default::default(),
                double_sided: false,
            },
            ViewerKind::Epub => Self::Epub {},
            ViewerKind::Font => Self::Font {},
            ViewerKind::Slides => Self::Slides {},
            ViewerKind::Score => Self::Score {
                zoom: ZoomState::default(),
                page: 0,
                layout: Default::default(),
            },
            ViewerKind::Compare => Self::Compare {
                other: Default::default(),
            },
        }
    }

    pub fn kind(&self) -> ViewerKind {
        match self {
            Self::Image { .. } => ViewerKind::Image,
            Self::Pdf { .. } => ViewerKind::Pdf,
            Self::Sheet { .. } => ViewerKind::Sheet,
            Self::Audio { .. } => ViewerKind::Audio,
            Self::Doc { .. } => ViewerKind::Doc,
            Self::Markdown { .. } => ViewerKind::Markdown,
            Self::Html { .. } => ViewerKind::Html,
            Self::Json { .. } => ViewerKind::Json,
            Self::Video { .. } => ViewerKind::Video,
            Self::Model3d { .. } => ViewerKind::Model3d,
            Self::Epub { .. } => ViewerKind::Epub,
            Self::Font { .. } => ViewerKind::Font,
            Self::Slides { .. } => ViewerKind::Slides,
            Self::Score { .. } => ViewerKind::Score,
            Self::Compare { .. } => ViewerKind::Compare,
        }
    }

    pub fn is_valid(&self) -> bool {
        match self {
            // Any sheet index is structurally valid; stale indices are clamped to
            // the workbook's sheet count when the viewer loads. Any audio position
            // is valid too; stale positions are clamped to the duration on load.
            Self::Image { zoom, .. }
            | Self::Pdf { zoom, .. }
            | Self::Score { zoom, .. }
            | Self::Sheet { zoom, .. }
            | Self::Doc { zoom, .. } => zoom.is_valid(),
            Self::Audio { speed, .. } => {
                speed.is_finite() && (MIN_AUDIO_SPEED..=MAX_AUDIO_SPEED).contains(speed)
            }
            Self::Markdown { .. }
            | Self::Html { .. }
            | Self::Json { .. }
            | Self::Video { .. }
            | Self::Model3d { .. }
            | Self::Epub { .. }
            | Self::Font { .. }
            | Self::Slides { .. }
            | Self::Compare { .. } => true,
        }
    }
}

/// Camera RAW subtype labels keyed by lowercase extension (#430): the
/// ImageIO-decodable RAW subtypes of the #422 spec list. Canon TIF RAW has
/// no extension of its own — its `.tif` files keep the TIFF label and route
/// through the same ImageIO seam.
const RAW_EXTENSIONS: &[(&str, &str)] = &[
    ("dng", "DNG"),
    ("cr2", "CR2"),
    ("cr3", "CR3"),
    ("crw", "CRW"),
    ("nef", "NEF"),
    ("nrw", "NRW"),
    ("nefx", "NEFX"),
    ("arw", "ARW"),
    ("srf", "SRF"),
    ("sr2", "SR2"),
    ("axr", "AXR"),
    ("raf", "RAF"),
    ("orf", "ORF"),
    ("rw2", "RW2"),
    ("raw", "RAW"),
    ("rwl", "RWL"),
    ("pef", "PEF"),
    ("srw", "SRW"),
    ("fff", "FFF"),
    ("3fr", "3FR"),
    ("iiq", "IIQ"),
    ("mos", "MOS"),
    ("dcr", "DCR"),
    ("erf", "ERF"),
    ("mrw", "MRW"),
    ("dxo", "DXO"),
];

/// Design, icon, GPU texture, and legacy raster labels keyed by lowercase
/// extension (#431): Adobe Photoshop (PSD), Apple Icon (ICNS), Windows Icon
/// (ICO), Targa (TGA), Silicon Graphics (SGI), Netpbm (PBM/PGM/PPM/PFM),
/// X Bitmap (XBM), DIB, GPU textures (KTX/KTX2/DDS/ASTC/PVR), and legacy
/// QuickDraw/fax images (PICT, PNTG, FPX, FAX).
const DESIGN_GPU_LEGACY_EXTENSIONS: &[(&str, &str)] = &[
    ("psd", "PSD"),
    ("icns", "ICNS"),
    ("ico", "ICO"),
    ("tga", "TGA"),
    ("sgi", "SGI"),
    ("rgb", "SGI"),
    ("pbm", "PBM"),
    ("pgm", "PGM"),
    ("ppm", "PPM"),
    ("pfm", "PFM"),
    ("xbm", "XBM"),
    ("dib", "DIB"),
    ("ktx", "KTX"),
    ("ktx2", "KTX2"),
    ("dds", "DDS"),
    ("astc", "ASTC"),
    ("pvr", "PVR"),
    ("pict", "PICT"),
    ("pct", "PICT"),
    ("pntg", "PNTG"),
    ("fpx", "FPX"),
    ("fax", "FAX"),
];

/// Design/icon/GPU/legacy label for a file extension (case-insensitive), or
/// `None` when the extension belongs to none of them.
pub fn design_gpu_legacy_format_from_extension(ext: &str) -> Option<&'static str> {
    DESIGN_GPU_LEGACY_EXTENSIONS
        .iter()
        .find(|(known, _)| ext.eq_ignore_ascii_case(known))
        .map(|(_, label)| *label)
}

/// True when `label` names a #431 design, icon, GPU texture, or legacy raster
/// format routed through the platform decode seam.
pub fn is_design_gpu_legacy_format(label: &str) -> bool {
    DESIGN_GPU_LEGACY_EXTENSIONS
        .iter()
        .any(|(_, l)| *l == label)
}

/// Camera RAW subtype label for a file extension (case-insensitive), or `None`
/// when the extension is not a recognized RAW subtype.
pub fn raw_format_from_extension(ext: &str) -> Option<&'static str> {
    RAW_EXTENSIONS
        .iter()
        .find(|(known, _)| ext.eq_ignore_ascii_case(known))
        .map(|(_, label)| *label)
}

/// True when `label` is one of the Camera RAW subtype labels (or the generic
/// Apple Raw JPEG label).
pub fn is_raw_image_format(label: &str) -> bool {
    label == "RAW" || RAW_EXTENSIONS.iter().any(|(_, l)| *l == label)
}

/// True when `label` names a format decoded in-process through the platform
/// ImageIO seam ([`crate::image_decoder`]) rather than the `image` crate: the
/// HEIC/HEIF/AVIF family, Camera RAW, JPEG XL, JPEG 2000, OpenEXR, Radiance
/// HDR, MPO, JPE, Apple Raw JPEG (#430), and the #431 design, icon, GPU
/// texture, and legacy raster set (PSD, ICNS, ICO, TGA, SGI, Netpbm, XBM,
/// DIB, KTX/KTX2/DDS/ASTC/PVR, PICT, PNTG, FPX, FAX).
pub fn is_imageio_decode_format(label: &str) -> bool {
    matches!(
        label,
        "HEIC" | "HEIF" | "AVIF" | "JXL" | "JP2" | "EXR" | "HDR" | "MPO" | "JPE" | "RAW"
    ) || is_raw_image_format(label)
        || is_design_gpu_legacy_format(label)
}

fn format_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("png") {
        Some("PNG")
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        Some("JPEG")
    } else if ext.eq_ignore_ascii_case("webp") {
        Some("WebP")
    } else if ext.eq_ignore_ascii_case("gif") {
        Some("GIF")
    } else if ext.eq_ignore_ascii_case("bmp") {
        Some("BMP")
    } else if ext.eq_ignore_ascii_case("tif") || ext.eq_ignore_ascii_case("tiff") {
        Some("TIFF")
    } else if ext.eq_ignore_ascii_case("svg") {
        Some("SVG")
    } else if ext.eq_ignore_ascii_case("dxf") {
        // Drawings share the vector surface (#646).
        Some("DXF")
    } else if ext.eq_ignore_ascii_case("heic") {
        Some("HEIC")
    } else if ext.eq_ignore_ascii_case("heif") || ext.eq_ignore_ascii_case("hif") {
        Some("HEIF")
    } else if ext.eq_ignore_ascii_case("avif") {
        Some("AVIF")
    } else if ext.eq_ignore_ascii_case("heifs") {
        // HEIF sequence container routes through the same ImageIO path (#430).
        Some("HEIF")
    } else if ext.eq_ignore_ascii_case("heics") {
        Some("HEIC")
    } else if ext.eq_ignore_ascii_case("avci") || ext.eq_ignore_ascii_case("avcs") {
        // AVC still-image/sequence containers share the AVIF decode path.
        Some("AVIF")
    } else if ext.eq_ignore_ascii_case("jxl") {
        Some("JXL")
    } else if ext.eq_ignore_ascii_case("jp2")
        || ext.eq_ignore_ascii_case("jpf")
        || ext.eq_ignore_ascii_case("jpx")
        || ext.eq_ignore_ascii_case("j2k")
        || ext.eq_ignore_ascii_case("j2c")
    {
        Some("JP2")
    } else if ext.eq_ignore_ascii_case("exr") {
        Some("EXR")
    } else if ext.eq_ignore_ascii_case("hdr") || ext.eq_ignore_ascii_case("pic") {
        Some("HDR")
    } else if ext.eq_ignore_ascii_case("mpo") {
        Some("MPO")
    } else if ext.eq_ignore_ascii_case("jpe") {
        Some("JPE")
    } else {
        raw_format_from_extension(ext).or_else(|| design_gpu_legacy_format_from_extension(ext))
    }
}

fn image_format_from_mime(mime: &str, ext_format: Option<&'static str>) -> Option<&'static str> {
    match mime {
        "image/png" => Some("PNG"),
        // MPO and JPE keep their own labels so the multi-picture container and
        // the .jpe alias route through the ImageIO seam (#430).
        "image/jpeg" => Some(match ext_format {
            Some("MPO") => "MPO",
            Some("JPE") => "JPE",
            _ => "JPEG",
        }),
        "image/webp" => Some("WebP"),
        "image/gif" => Some("GIF"),
        "image/bmp" => Some("BMP"),
        "image/tiff" => Some("TIFF"),
        "image/heif" => Some(if ext_format == Some("HEIF") {
            "HEIF"
        } else {
            "HEIC"
        }),
        "image/avif" => Some("AVIF"),
        "image/jp2" => Some("JP2"),
        "image/jxl" => Some("JXL"),
        "image/x-exr" => Some("EXR"),
        "image/vnd.radiance" => Some("HDR"),
        // #431 design/icon formats `infer` identifies by magic: PSD and ICO
        // bytes win over a misnamed extension with these mappings.
        "image/vnd.adobe.photoshop" => Some("PSD"),
        "image/vnd.microsoft.icon" => Some("ICO"),
        "image/x-icns" => Some("ICNS"),
        // Canon CR2 (#422 review): `infer` sniffs the magic but had no
        // mapping, so CR2 content routed to the editor. A recognized RAW
        // extension refines the subtype; bare CR2 magic keeps CR2.
        "image/x-canon-cr2" => Some(match ext_format {
            Some(raw) if is_raw_image_format(raw) => raw,
            _ => "CR2",
        }),
        // XML-prefixed SVGs match infer's `text/xml` rule; keep SVG only for `.svg`.
        "text/xml" if ext_format == Some("SVG") => Some("SVG"),
        // Known non-image types (PDF, archives, executables, etc.) keep existing behavior.
        _ => None,
    }
}

/// Detect ISO-BMFF `ftyp` still-image brands (`heic`, `heix`, `hevc`, `hevx`,
/// `heim`, `heis`, `hevm`/`hevs`/`hevf` sequence brands, `mif1`/`msf1`+HEIF/AVIF,
/// `avif`/`avis`, `avci`/`avcs`) that `infer` may not classify on its own (for
/// example `mif1` with `heif` or `hevc` brands), plus the Canon RAW `crx`
/// container (#430).
fn detect_isobmff_image_format(
    buf: &[u8],
    ext_format: Option<&'static str>,
) -> Option<&'static str> {
    if buf.len() < 16 || &buf[4..8] != b"ftyp" {
        return None;
    }
    let ftyp_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if ftyp_len < 16 {
        return None;
    }
    let end = ftyp_len.min(buf.len());
    let major = &buf[8..12];
    let heif_label = if ext_format == Some("HEIF") {
        "HEIF"
    } else {
        "HEIC"
    };
    if matches!(major, b"avif" | b"avis" | b"avci" | b"avcs") {
        return Some("AVIF");
    }
    if matches!(major, b"crx ") {
        return Some("CR3");
    }
    if matches!(
        major,
        b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs" | b"hevf"
    ) {
        return Some(heif_label);
    }
    let mut has_heif = false;
    let mut offset = 16;
    while offset + 4 <= end {
        let brand = &buf[offset..offset + 4];
        if matches!(brand, b"avif" | b"avis" | b"avci" | b"avcs") {
            return Some("AVIF");
        }
        if matches!(brand, b"crx ") {
            return Some("CR3");
        }
        if matches!(
            brand,
            b"heic"
                | b"heix"
                | b"hevc"
                | b"hevx"
                | b"heim"
                | b"heis"
                | b"heif"
                | b"hevm"
                | b"hevs"
                | b"hevf"
        ) {
            has_heif = true;
        }
        offset += 4;
    }
    if has_heif {
        return Some(heif_label);
    }
    if matches!(major, b"mif1" | b"msf1") && matches!(ext_format, Some("HEIC" | "HEIF")) {
        return ext_format;
    }
    None
}

/// Content-only magic for the #431 design, icon, GPU texture, and legacy
/// raster set: Photoshop (PSD), Apple ICNS, Khronos KTX/KTX2, DirectDraw
/// Surface (DDS), ASTC, PowerVR (PVR), Silicon Graphics (SGI), the Netpbm
/// family (PBM/PGM/PPM, PFM), MacPaint (PNTG), QuickDraw PICT v2, and X
/// Bitmap (XBM). None of these need an extension, so they double as the
/// extensionless Kind sniffer's magic table. Signature-less or weak-header
/// formats (TGA, DIB, FPX, FAX) deliberately have no entry: classification
/// falls back to the extension.
fn detect_design_gpu_legacy_magic_format(buf: &[u8]) -> Option<&'static str> {
    // Adobe Photoshop.
    if buf.starts_with(b"8BPS") {
        return Some("PSD");
    }
    // Apple Icon (container length follows the signature).
    if buf.starts_with(b"icns") && buf.len() >= 8 {
        return Some("ICNS");
    }
    // Khronos KTX and KTX2 container identifiers.
    if buf.starts_with(&[
        0xAB, b'K', b'T', b'X', b' ', b'1', b'1', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
    ]) {
        return Some("KTX");
    }
    if buf.starts_with(&[
        0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
    ]) {
        return Some("KTX2");
    }
    // DirectDraw Surface (signature plus full 128-byte header).
    if buf.starts_with(b"DDS ") && buf.len() >= 128 {
        return Some("DDS");
    }
    // Khronos ASTC.
    if buf.starts_with(&[0x13, 0xAB, 0xA1, 0x5C]) {
        return Some("ASTC");
    }
    // PowerVR: v3 signature (the legacy v2 header stores the same version
    // word little-endian at offset 0).
    if buf.starts_with(b"PVR\x03") {
        return Some("PVR");
    }
    // Silicon Graphics RGB (0x01DA magic, sane storage/bytes-per-channel).
    if buf.len() >= 4 && buf[0] == 0x01 && buf[1] == 0xDA && buf[2] <= 1 && buf[3] <= 3 {
        return Some("SGI");
    }
    // Netpbm family: P1..P6 (PBM/PGM/PPM, ASCII and binary) and PFM float
    // maps. The magic needs a whitespace separator and then actual digit
    // content (dimensions) before any other prose, so text like
    // `P1 incident: db down` stays out (#422 review).
    if buf.len() >= 3
        && buf[0] == b'P'
        && buf[2].is_ascii_whitespace()
        && matches!(buf[1], b'1'..=b'6' | b'F' | b'f')
        && netpbm_header_has_dimensions(buf)
    {
        return match buf[1] {
            b'1' | b'4' => Some("PBM"),
            b'2' | b'5' => Some("PGM"),
            b'3' | b'6' => Some("PPM"),
            _ => Some("PFM"),
        };
    }
    // MacPaint: "PNTG" at the fixed offset 74 of the 512-byte header.
    if buf.len() >= 78 && &buf[74..78] == b"PNTG" {
        return Some("PNTG");
    }
    // QuickDraw PICT v2: Header op 0x0011 followed by VersionOp 0x02FF after
    // the 512-byte reserved header.
    if buf.len() >= 526 && &buf[512..514] == &[0x00, 0x11] && &buf[514..516] == &[0x02, 0xFF] {
        return Some("PICT");
    }
    // X Bitmap: an actual `#define <name>_width <digits>` line plus a
    // matching `_height` define, the name a valid C identifier — so a C
    // header like `#define MAX_width 80` stays out (#422 review). Checked
    // after the binary magics so real image containers win.
    if buf.starts_with(b"#define")
        && xbm_has_define(buf, b"_width")
        && xbm_has_define(buf, b"_height")
    {
        return Some("XBM");
    }
    None
}

/// True when `buf`'s first 512 bytes hold a `#define <name><suffix> <digits>`
/// line with `name` a non-empty C identifier ([A-Za-z_][A-Za-z0-9_]*).
fn xbm_has_define(buf: &[u8], suffix: &[u8]) -> bool {
    let head = &buf[..buf.len().min(512)];
    head.split(|&b| b == b'\n').any(|line| {
        if !line.starts_with(b"#define") {
            return false;
        }
        let rest = &line[b"#define".len()..];
        let mut words = rest
            .split(u8::is_ascii_whitespace)
            .filter(|word| !word.is_empty());
        let Some(name) = words.next() else {
            return false;
        };
        let Some(value) = words.next() else {
            return false;
        };
        if words.next().is_some()
            || !name.ends_with(suffix)
            || name.len() == suffix.len()
            || !value.iter().all(u8::is_ascii_digit)
            || value.is_empty()
        {
            return false;
        }
        let ident = &name[..name.len() - suffix.len()];
        if !(ident[0] == b'_' || ident[0].is_ascii_alphabetic()) {
            return false;
        }
        ident
            .iter()
            .all(|&b| b == b'_' || b.is_ascii_alphanumeric())
    })
}

/// True when a Netpbm header carries actual dimension digits within 4 KiB of
/// the magic, skipping whitespace and `#` comment lines; any other text
/// before the first digit disqualifies.
fn netpbm_header_has_dimensions(buf: &[u8]) -> bool {
    let end = buf.len().min(3 + 4096);
    let mut at = 3;
    while at < end {
        let byte = buf[at];
        if byte.is_ascii_digit() {
            return true;
        }
        if byte == b'#' {
            while at < end && buf[at] != b'\n' {
                at += 1;
            }
            at += 1;
            continue;
        }
        if byte.is_ascii_whitespace() {
            at += 1;
            continue;
        }
        return false;
    }
    false
}

/// Magic-byte detection for ImageIO-seam formats `infer` does not know (#430):
/// JPEG XL (codestream and container), JPEG 2000 (container and raw
/// codestream), OpenEXR, Radiance HDR/PIC, Fujifilm RAF, Minolta MRW, Olympus
/// ORF, and TIFF-family Camera RAW (refined by a recognized RAW extension,
/// since TIFF magic alone cannot identify the subtype). Runs after
/// [`detect_isobmff_image_format`], which covers CR3's `ftyp crx ` container,
/// and includes the #431 design/icon/GPU/legacy magic set.
pub fn detect_imageio_magic_format(
    buf: &[u8],
    ext_format: Option<&'static str>,
) -> Option<&'static str> {
    detect_design_gpu_legacy_magic_format(buf).or_else(|| {
        // JPEG XL: raw codestream (FF 0A) and container (signature box "JXL ").
        if buf.starts_with(&[0xFF, 0x0A]) {
            return Some("JXL");
        }
        if buf.len() >= 12 && buf[..4] == [0x00, 0x00, 0x00, 0x0C] {
            if &buf[4..12] == b"JXL \x0D\x0A\x87\x0A" {
                return Some("JXL");
            }
            // JPEG 2000 container (jP signature box).
            if &buf[4..12] == b"jP  \x0D\x0A\x87\x0A" {
                return Some("JP2");
            }
        }
        // Raw JPEG 2000 codestream.
        if buf.starts_with(&[0xFF, 0x4F, 0xFF, 0x51]) {
            return Some("JP2");
        }
        // OpenEXR.
        if buf.starts_with(&[0x76, 0x2F, 0x31, 0x01]) {
            return Some("EXR");
        }
        // Radiance HDR/PIC.
        if buf.starts_with(b"#?RADIANCE") || buf.starts_with(b"#?RGBE") {
            return Some("HDR");
        }
        // Fujifilm RAF.
        if buf.starts_with(b"FUJIFILMCCD-RAW") {
            return Some("RAF");
        }
        // Canon CRW: `II*\0` followed by the `HEAPCCDR` heap marker (#422
        // review). `infer` has no rule for it; ImageIO cannot decode legacy
        // CRW, but it must still route to the Image viewer's honest error
        // card instead of the editor.
        if buf.starts_with(b"II\x2a\x00HEAPCCDR") {
            return Some("CRW");
        }
        // Minolta MRW.
        if buf.starts_with(&[0x00, b'M', b'R', b'M']) {
            return Some("MRW");
        }
        // Olympus ORF (both byte orders of its TIFF-variant marker).
        if buf.starts_with(b"IIRO") || buf.starts_with(b"IIRR") {
            return Some("ORF");
        }
        // TIFF-family RAW: TIFF magic plus a recognized RAW extension names the
        // subtype; a plain `.tif`/`.tiff` (or unknown extension) keeps TIFF.
        let tiff = buf.starts_with(&[0x49, 0x49, 0x2A, 0x00])
            || buf.starts_with(&[0x4D, 0x4D, 0x00, 0x2A]);
        if tiff && ext_format.is_some_and(is_raw_image_format) {
            return ext_format;
        }
        None
    })
}

/// Classify a supported image format using extension first, then `infer`
/// magic-byte sniffing (plus ISO-BMFF HEIF/AVIF brand inspection and the
/// ImageIO-seam magic set) as the deciding/correcting step.
pub fn detect_image_format_from_bytes(path: &Path, head: Option<&[u8]>) -> Option<&'static str> {
    // A comic is a ZIP or RAR the image viewer pages through (#635).
    if let Some(label) = crate::comics::comic_label(path) {
        return Some(label);
    }
    let ext_format = format_from_extension(path);
    let Some(buf) = head else {
        return ext_format;
    };
    match infer::get(buf) {
        Some(ty) => {
            let mime = ty.mime_type();
            if mime == "image/svg+xml" {
                return Some("SVG");
            }
            // Apple Raw JPEG: a JPEG container carrying Apple's raw payload;
            // classify it as RAW so it routes through the ImageIO seam (#430).
            if mime == "image/jpeg" && buf.windows(8).any(|w| w == b"AppleRaw") {
                return Some("RAW");
            }
            // TIFF-family Camera RAW: the bytes are a TIFF container, but the
            // recognized RAW extension names the subtype ImageIO decodes (#430).
            if mime == "image/tiff" && ext_format.is_some_and(is_raw_image_format) {
                return ext_format;
            }
            // Known binary magic (images, PDF, archives, audio, executables)
            // wins over a misnamed extension: the format maps from the mime
            // alone, so a PNG named `.svg` stays `PNG` and PDF/zip content
            // named `.svg` never reaches the SVG image viewer (#377).
            image_format_from_mime(mime, ext_format)
        }
        None => detect_isobmff_image_format(buf, ext_format)
            .or_else(|| detect_imageio_magic_format(buf, ext_format))
            .or_else(|| {
                // `.svg` files with textual SVG preambles (BOM, whitespace,
                // XML declaration, DOCTYPE, comments, `<svg`) classify as SVG
                // even when `infer` sees no type; other text keeps the
                // extension fallback.
                (ext_format == Some("SVG") && looks_like_svg_preamble(buf)).then_some("SVG")
            })
            .or(ext_format),
    }
}

/// True when bytes plausibly begin SVG text: a UTF-8 or UTF-16 BOM, ASCII
/// whitespace, an XML declaration, an SVG DOCTYPE, XML comments, or an `<svg`
/// preamble tag. Only consulted for `.svg` extensions when no binary magic
/// signature matched (#377).
pub fn looks_like_svg_preamble(buf: &[u8]) -> bool {
    let mut body = buf;
    if let Some(rest) = body.strip_prefix(&[0xEF, 0xBB, 0xBF][..]) {
        body = rest;
    } else if body.starts_with(&[0xFF, 0xFE]) || body.starts_with(&[0xFE, 0xFF]) {
        return true;
    }
    let trimmed = {
        let mut start = 0;
        while start < body.len() && (body[start] as char).is_ascii_whitespace() {
            start += 1;
        }
        &body[start..]
    };
    let starts_with_ignore_case = |prefix: &[u8]| {
        trimmed.len() >= prefix.len() && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix)
    };
    if starts_with_ignore_case(b"<svg") {
        return true;
    }
    if starts_with_ignore_case(b"<?xml") || starts_with_ignore_case(b"<!--") {
        return true;
    }
    if starts_with_ignore_case(b"<!doctype") {
        let head_end = trimmed.len().min(1024);
        let head = &trimmed[..head_end];
        return head.windows(3).any(|w| w.eq_ignore_ascii_case(b"svg"));
    }
    false
}

const SVG_XMLNS: &str = "http://www.w3.org/2000/svg";

/// A rendering-time SVG rejection or XML diagnostic.
///
/// Malformed XML keeps the exact `line`/`column` from the parser.
pub type SvgPrepareError = SvgXmlError;

fn svg_prepare_error(message: impl Into<String>) -> SvgPrepareError {
    SvgPrepareError {
        line: 1,
        col: 1,
        message: message.into(),
    }
}

/// Prepared SVG source ready for safe rasterization.
#[derive(Debug)]
pub struct PreparedSvg {
    /// Normalized source (the default SVG namespace is injected in memory when
    /// the root `<svg>` element omits `xmlns`; the file on disk is untouched).
    pub text: String,
}

/// Enforce the [`MAX_SVG_INSPECT_BYTES`] cap, reject non-SVG XML roots cleanly,
/// preserve exact [`SvgXmlError`] line/column diagnostics on malformed XML, and
/// inject the default SVG XML namespace in memory when the root `<svg>` element
/// omits it. Pure: never touches the file on disk (#377).
pub fn prepare_svg_for_render(text: &str) -> Result<PreparedSvg, SvgPrepareError> {
    if text.len() > MAX_SVG_INSPECT_BYTES {
        return Err(svg_prepare_error("SVG exceeds 4 MiB inspection limit"));
    }
    let doc = match roxmltree::Document::parse(text) {
        Ok(doc) => doc,
        Err(err) => {
            let pos = err.pos();
            return Err(SvgPrepareError {
                line: pos.row as usize,
                col: pos.col as usize,
                message: err.to_string(),
            });
        }
    };
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        return Err(svg_prepare_error(format!(
            "Not an SVG document: root element is <{}>",
            root.tag_name().name()
        )));
    }
    let missing_ns = root.tag_name().namespace().is_none()
        && !root
            .attributes()
            .any(|a| a.namespace().is_none() && a.name() == "xmlns");
    if !missing_ns {
        return Ok(PreparedSvg {
            text: text.to_owned(),
        });
    }
    // Inject `xmlns="http://www.w3.org/2000/svg"` into the opening `<svg` tag
    // in memory only. usvg requires the namespace to parse the tree.
    let mut out = String::with_capacity(text.len() + SVG_XMLNS.len() + 10);
    let bytes = text.as_bytes();
    let mut injected = false;
    let mut i = 0;
    while i < text.len() {
        if !injected
            && bytes[i..].starts_with(b"<svg")
            && bytes
                .get(i + 4)
                .is_some_and(|c| c.is_ascii_whitespace() || *c == b'>' || *c == b'/')
        {
            out.push_str("<svg xmlns=\"");
            out.push_str(SVG_XMLNS);
            out.push('"');
            injected = true;
            i += 4;
            continue;
        }
        let ch = text[i..].chars().next().expect("char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    debug_assert!(injected, "root <svg> tag must exist in well-formed source");
    Ok(PreparedSvg { text: out })
}

/// Maximum raster pixel size for one SVG axis, matching the raster-image cap.
pub const SVG_RASTER_MAX_PX: u32 = 8192;

/// Rounds and clamps SVG logical dimensions to at least 1×1 px.
pub fn clamp_svg_logical_size(width: f64, height: f64) -> (u32, u32) {
    let clamp = |v: f64| -> u32 {
        if !v.is_finite() {
            return 1;
        }
        (v.round() as i64).clamp(1, u32::MAX as i64) as u32
    };
    (clamp(width), clamp(height))
}

/// Initial re-rasterization multiplier over the displayed size (2x Retina),
/// shared by the zoom/viewport planner and the pane-side rasterizer.
pub const SVG_RASTER_SCALE: f64 = 2.0;

/// Pure zoom/viewport raster-target planner (#378): given an SVG's clamped
/// logical size, the current effective zoom scale, and the viewport bounds,
/// plan the raster dimensions. The scale factor `SVG_RASTER_SCALE * zoom`
/// preserves aspect ratio for both axes (one shared factor, never per-axis),
/// and is reduced proportionally when the largest axis would exceed
/// [`SVG_RASTER_MAX_PX`] so Metal texture limits are never exceeded. A
/// non-finite or non-positive `zoom` falls back to the shrink-to-fit scale for
/// `viewport` (never upscaling past 100%). Returns the raster target and
/// whether the limit actually downscaled the zoomed target.
pub fn plan_svg_zoom_raster_target(
    logical: (u32, u32),
    zoom: f64,
    viewport: (f64, f64),
) -> ((u32, u32), bool) {
    let fit = ZoomState::fit_scale(logical.0 as f64, logical.1 as f64, viewport.0, viewport.1);
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        fit
    };
    let scale = zoom * SVG_RASTER_SCALE;
    let scaled_w = logical.0 as f64 * scale;
    let scaled_h = logical.1 as f64 * scale;
    let max_axis = scaled_w.max(scaled_h);
    let capped = max_axis > SVG_RASTER_MAX_PX as f64;
    let reduce = if capped {
        SVG_RASTER_MAX_PX as f64 / max_axis
    } else {
        1.0
    };
    let clamp = |v: f64| -> u32 {
        if !v.is_finite() || v < 1.0 {
            return 1;
        }
        ((v * reduce).round() as i64).clamp(1, SVG_RASTER_MAX_PX as i64) as u32
    };
    ((clamp(scaled_w), clamp(scaled_h)), capped)
}

/// Pure bounded raster-target planner (#377): scale the clamped logical size by
/// `scale` (2x Retina) and clamp each axis to `1..=[SVG_RASTER_MAX_PX]`.
/// Returns the raster target and whether the limit actually capped an axis
/// (only then may the viewer report downsampling).
pub fn plan_svg_raster_target(logical: (u32, u32), scale: f64) -> ((u32, u32), bool) {
    let cap = |v: f64| -> u32 {
        if !v.is_finite() || v < 1.0 {
            return 1;
        }
        (v.round() as u32).clamp(1, SVG_RASTER_MAX_PX)
    };
    let scaled_w = logical.0 as f64 * scale;
    let scaled_h = logical.1 as f64 * scale;
    let target = (cap(scaled_w), cap(scaled_h));
    let capped = scaled_w > SVG_RASTER_MAX_PX as f64 || scaled_h > SVG_RASTER_MAX_PX as f64;
    (target, capped)
}

fn is_pdf_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Extension match, ASCII-case-insensitive, used by the Preview document
/// bundle routes (#435).
fn extension_is(path: &Path, wanted: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(wanted))
}

/// Spreadsheet file label used by the inspector, from the extension only.
pub fn spreadsheet_format_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("xlsx") {
        Some("XLSX")
    } else if ext.eq_ignore_ascii_case("xlsm") {
        Some("XLSM")
    } else if ext.eq_ignore_ascii_case("xls") {
        Some("XLS")
    } else if ext.eq_ignore_ascii_case("ods") {
        Some("ODS")
    } else if ext.eq_ignore_ascii_case("xlsb") {
        Some("XLSB")
    } else if ext.eq_ignore_ascii_case("csv") {
        Some("CSV")
    } else if ext.eq_ignore_ascii_case("tsv") {
        Some("TSV")
    } else {
        None
    }
}

/// Audio file label used by the inspector, from the extension only.
pub fn audio_format_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("wav") {
        Some("WAV")
    } else if ext.eq_ignore_ascii_case("aif")
        || ext.eq_ignore_ascii_case("aiff")
        || ext.eq_ignore_ascii_case("aifc")
    {
        Some("AIFF")
    } else if ext.eq_ignore_ascii_case("caf") {
        Some("CAF")
    } else if ext.eq_ignore_ascii_case("mp3") {
        Some("MP3")
    } else if ext.eq_ignore_ascii_case("flac") {
        Some("FLAC")
    } else if ext.eq_ignore_ascii_case("ogg") || ext.eq_ignore_ascii_case("oga") {
        Some("OGG")
    } else if ext.eq_ignore_ascii_case("opus") {
        Some("OPUS")
    } else if ext.eq_ignore_ascii_case("m4a") {
        Some("M4A")
    } else if ext.eq_ignore_ascii_case("aac") {
        Some("AAC")
    } else if ext.eq_ignore_ascii_case("m4r") {
        Some("M4R")
    } else if ext.eq_ignore_ascii_case("wma") {
        Some("WMA")
    } else if ext.eq_ignore_ascii_case("ac3") {
        Some("AC3")
    } else if ext.eq_ignore_ascii_case("amr") {
        Some("AMR")
    } else {
        None
    }
}

/// Word/OpenDocument label used by the inspector, from the extension only.
/// Legacy binary `.doc` stays out of scope and maps to `None`.
pub fn doc_format_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("docx") {
        Some("DOCX")
    } else if ext.eq_ignore_ascii_case("odt") {
        Some("ODT")
    } else if ext.eq_ignore_ascii_case("rtf") {
        Some("RTF")
    } else {
        None
    }
}

/// `infer` reports specific audio types (matched before any generic container
/// rule); this list is its full v1 audio mime set. `video/mp4` stays
/// unclassified so generic MPEG-4 video does not open the audio viewer.
fn is_audio_mime(mime: &str) -> bool {
    matches!(
        mime,
        "audio/mpeg"
            | "audio/x-wav"
            | "audio/x-aiff"
            | "audio/x-flac"
            | "audio/ogg"
            | "audio/opus"
            | "audio/m4a"
            | "audio/aac"
    )
}

/// Classify an audio format label from `infer` audio mimes first (content wins
/// over misnamed extensions), falling back to the extension when bytes are
/// unavailable or unrecognized.
pub fn detect_audio_format_from_bytes(path: &Path, head: Option<&[u8]>) -> Option<&'static str> {
    let ext_format = audio_format_from_extension(path);
    let Some(buf) = head else {
        return ext_format;
    };
    if buf.starts_with(b"caff\0\x01") {
        return Some("CAF");
    }
    match infer::get(buf) {
        Some(ty) => match ty.mime_type() {
            "audio/mpeg" => Some("MP3"),
            "audio/x-wav" => Some("WAV"),
            "audio/x-aiff" => Some("AIFF"),
            "audio/x-flac" => Some("FLAC"),
            "audio/ogg" => Some("OGG"),
            "audio/opus" => Some("OPUS"),
            "audio/m4a" => Some("M4A"),
            "audio/aac" => Some("AAC"),
            // Known non-audio types (PDF, images, video, archives, etc.) keep
            // existing behavior instead of trusting the extension.
            _ => None,
        },
        None => ext_format,
    }
}

pub fn detect_audio_format(path: &Path) -> Option<&'static str> {
    let head = read_magic_head(path).ok()?;
    detect_audio_format_from_bytes(path, head.as_deref())
}

/// `infer` reports specific OOXML/OLE2 spreadsheet types (matched before its
/// generic zip rule), so xlsx/xlsm/xls bytes win over the extension while
/// non-spreadsheet zip content (docx, plain archives) stays unclassified.
fn is_spreadsheet_mime(mime: &str) -> bool {
    matches!(
        mime,
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/vnd.ms-excel"
    )
}

/// `infer` reports the Word OOXML and OpenDocument Text types (matched before
/// its generic zip rule; the ODT rule reads the package's stored `mimetype`
/// member), so docx/odt bytes win over misnamed extensions. Legacy
/// `application/msword` (binary `.doc`) stays out of scope and never opens
/// the doc viewer.
fn is_doc_mime(mime: &str) -> bool {
    matches!(
        mime,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | crate::odt::ODT_MIMETYPE
    )
}

fn is_slides_mime(mime: &str) -> bool {
    matches!(
        mime,
        "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/vnd.oasis.opendocument.presentation"
    )
}

fn read_magic_head(path: &Path) -> Result<Option<Vec<u8>>, ()> {
    // Image/PDF magic sits at offset 0, but `infer`'s OOXML rule scans zip local
    // file headers several KiB deep to tell xlsx from docx, so read enough head
    // for spreadsheet detection to work on real files.
    const MAGIC_HEAD_LEN: usize = 8192;
    let meta = std::fs::metadata(path).ok();
    if meta.as_ref().is_some_and(|m| m.is_dir()) {
        return Err(());
    }
    if meta.as_ref().is_some_and(|m| m.is_file()) {
        let mut file = File::open(path).map_err(|_| ())?;
        let mut buf = Vec::with_capacity(MAGIC_HEAD_LEN);
        let _ = (&mut file)
            .take(MAGIC_HEAD_LEN as u64)
            .read_to_end(&mut buf);
        Ok(Some(buf))
    } else {
        Ok(None)
    }
}

pub fn detect_image_format(path: &Path) -> Option<&'static str> {
    let head = read_magic_head(path).ok()?;
    detect_image_format_from_bytes(path, head.as_deref())
}

/// Classify a viewer kind (image vs PDF vs spreadsheet vs audio) using `infer`
/// magic-byte sniffing first so content overrides misnamed extensions, falling
/// back to extension when bytes are unavailable or unrecognized (so
/// corrupt/missing files open their error card).
/// Markdown's format label, from the `.md`/`.markdown` extension only.
/// Classification for these extensions never sniffs content: a `.md` file
/// previews as Markdown whatever bytes it holds.
pub fn markdown_format_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    let md = crate::languages::language_by_id("markdown")?;
    md.extensions
        .iter()
        .any(|known| ext.eq_ignore_ascii_case(known))
        .then_some("Markdown")
}

/// True for `.html`/`.htm`/`.xhtml` (case-insensitive) — the extensions of
/// the HTML language. Classification never sniffs content, like Markdown.
pub fn is_html_path(path: &Path) -> bool {
    crate::languages::current_language(Some(path)) == "html"
}

pub fn detect_kind_from_bytes(path: &Path, head: Option<&[u8]>) -> Option<ViewerKind> {
    // Extension-only, ahead of any content sniffing.
    if markdown_format_from_extension(path).is_some() {
        return Some(ViewerKind::Markdown);
    }
    if is_html_path(path) {
        return Some(ViewerKind::Html);
    }
    // By extension, so a damaged font still opens the viewer's error card.
    if crate::fonts::is_font_path(path) {
        return Some(ViewerKind::Font);
    }
    // Delimited text has no magic bytes: classification is extension-only,
    // and misnamed content keeps the extension's own classification.
    if matches!(
        spreadsheet_format_from_extension(path),
        Some("CSV") | Some("TSV")
    ) {
        return Some(ViewerKind::Sheet);
    }
    if crate::model3d::detect(path, head).is_some() {
        return Some(ViewerKind::Model3d);
    }
    // PDF-compatible Adobe Illustrator files (#435): a leading `%PDF` stream
    // opens the PDF viewer even when `infer`'s scan window misses it later in
    // the file. Illustrator PostScript without a PDF stream stays `None` so
    // `file_route` can send it to read-only inspection instead.
    if extension_is(path, "ai") && head.is_some_and(|b| b.starts_with(b"%PDF")) {
        return Some(ViewerKind::Pdf);
    }
    // Presentations (#634). `.ppt` and `.key` need matching content: `.key`
    // is just as often a private key.
    let slides = crate::slides::is_package_path(path)
        || (crate::slides::has_extension(path, &["ppt"])
            && head.is_some_and(|b| b.starts_with(&[0xD0, 0xCF, 0x11, 0xE0])))
        || (crate::slides::has_extension(path, &["key"])
            && head.is_some_and(|b| b.starts_with(b"PK\x03\x04")));
    let ext_kind = if is_pdf_extension(path) {
        Some(ViewerKind::Pdf)
    } else if slides {
        Some(ViewerKind::Slides)
    } else if spreadsheet_format_from_extension(path).is_some() {
        Some(ViewerKind::Sheet)
    } else if audio_format_from_extension(path).is_some() {
        Some(ViewerKind::Audio)
    } else if doc_format_from_extension(path).is_some() {
        Some(ViewerKind::Doc)
    } else if format_from_extension(path).is_some() {
        Some(ViewerKind::Image)
    } else {
        None
    };
    let Some(buf) = head else {
        return ext_kind;
    };
    if buf.starts_with(b"caff\0\x01") {
        return Some(ViewerKind::Audio);
    }
    match infer::get(buf) {
        Some(ty) if ty.mime_type() == "application/pdf" => Some(ViewerKind::Pdf),
        Some(ty) if is_slides_mime(ty.mime_type()) => Some(ViewerKind::Slides),
        // Packages `infer` reports generically, and legacy or encrypted OLE2.
        Some(_) if slides => Some(ViewerKind::Slides),
        Some(ty)
            if is_spreadsheet_mime(ty.mime_type())
                || ty.mime_type() == "application/vnd.oasis.opendocument.spreadsheet"
                || (ty.mime_type() == "application/zip"
                    && ext_kind == Some(ViewerKind::Sheet)
                    && buf.len() >= 30
                    && buf
                        .windows(4)
                        .any(|w| w == b"xl/_" || w == b"mime" || w == b"[Con")) =>
        {
            Some(ViewerKind::Sheet)
        }
        // ODS and XLSB are ZIP packages whose first member may not give the
        // type away; calamine reads them and reports anything else.
        Some(ty)
            if ty.mime_type() == "application/zip"
                && (extension_is(path, "ods") || extension_is(path, "xlsb")) =>
        {
            Some(ViewerKind::Sheet)
        }
        Some(ty) if is_audio_mime(ty.mime_type()) => Some(ViewerKind::Audio),
        Some(ty) if is_doc_mime(ty.mime_type()) => Some(ViewerKind::Doc),
        // RTF routes by extension (#542); RTF text under another name keeps
        // that name's route.
        Some(ty)
            if ty.mime_type() == "application/rtf"
                && doc_format_from_extension(path) == Some("RTF") =>
        {
            Some(ViewerKind::Doc)
        }
        Some(ty)
            if image_format_from_mime(ty.mime_type(), format_from_extension(path)).is_some() =>
        {
            Some(ViewerKind::Image)
        }
        // `infer`'s OOXML scan misses real docx archives whose large early
        // parts push later zip local headers past its scan window, reporting
        // a generic zip. A generic-zip result therefore keeps the .docx
        // extension eligible for the doc viewer, whose error card handles
        // archives that are not documents after all. Other known types (e.g.
        // legacy OLE2 .doc misnamed .docx) stay out of scope.
        Some(ty)
            if ty.mime_type() == "application/zip" && doc_format_from_extension(path).is_some() =>
        {
            Some(ViewerKind::Doc)
        }
        Some(_) => None,
        None => detect_isobmff_image_format(buf, format_from_extension(path))
            .map(|_| ViewerKind::Image)
            .or_else(|| {
                // ImageIO-seam magic (#430): Camera RAW containers (RAF/MRW/
                // ORF/TIFF-family RAW), JPEG XL, JPEG 2000, OpenEXR, Radiance
                // HDR, and Apple Raw JPEG route to the Image viewer even with
                // no recognized extension.
                detect_imageio_magic_format(buf, format_from_extension(path))
                    .map(|_| ViewerKind::Image)
            })
            .or(ext_kind),
    }
}

/// Video container label used by classification and read-only inspection, from
/// the extension only.
pub fn video_format_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("mp4") {
        Some("MP4")
    } else if ext.eq_ignore_ascii_case("m4v") {
        Some("M4V")
    } else if ext.eq_ignore_ascii_case("mov") {
        Some("MOV")
    } else if ext.eq_ignore_ascii_case("mkv") {
        Some("MKV")
    } else if ext.eq_ignore_ascii_case("webm") {
        Some("WebM")
    } else {
        None
    }
}

/// Codec honesty (#408): whether a detected video container is one the
/// native AVKit player can actually decode (`MP4`, `MOV`, `M4V`). `MKV`
/// and `WebM` still open the Video viewer but must show the
/// unsupported-container card instead of handing AVFoundation a file it
/// cannot play.
pub fn av_playable_video_container(format: Option<&str>) -> bool {
    matches!(format, Some("MP4" | "MOV" | "M4V"))
}

/// Classify a supported video container (`MP4`, `M4V`, `MOV`, `MKV`, `WebM`)
/// from magic bytes first so content overrides misnamed extensions, falling
/// back to the extension when bytes are unavailable or unrecognized (so corrupt
/// video files still open their read-only card instead of an editor).
/// Non-video containers (M4A audio, HEIC/AVIF images, PNG, PDF, archives)
/// return `None`.
pub fn detect_video_format_from_bytes(path: &Path, head: Option<&[u8]>) -> Option<&'static str> {
    let ext_format = video_format_from_extension(path);
    let Some(buf) = head else {
        return ext_format;
    };
    // Explicit ISO-BMFF ftyp brand inspection keeps MOV/MP4/M4V distinct and
    // never steals M4A audio or HEIC/AVIF image brands.
    if buf.len() >= 12 && &buf[4..8] == b"ftyp" {
        return match &buf[8..12] {
            b"qt  " => Some("MOV"),
            b"M4V " | b"m4v " => Some("M4V"),
            b"M4A " | b"M4B " | b"M4P " | b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1"
            | b"msf1" | b"avif" | b"avis" => None,
            b"isom" | b"iso2" | b"iso3" | b"iso4" | b"iso5" | b"iso6" | b"mp41" | b"mp42"
            | b"avc1" | b"mp71" | b"dash" | b"msdh" | b"msix" | b"3gp4" | b"3gp5" | b"3gp6"
            | b"f4v " => Some(match ext_format {
                Some("M4V") => "M4V",
                Some("MOV") => "MOV",
                _ => "MP4",
            }),
            _ => match infer::get(buf).map(|t| t.mime_type()) {
                Some("video/quicktime") => Some("MOV"),
                Some("video/x-m4v") => Some("M4V"),
                Some("video/mp4") => Some(if ext_format == Some("M4V") {
                    "M4V"
                } else {
                    "MP4"
                }),
                Some(_) => None,
                None => ext_format,
            },
        };
    }
    // Explicit EBML header inspection distinguishes WebM from Matroska (MKV).
    if buf.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let scan = &buf[..buf.len().min(256)];
        if scan.windows(4).any(|w| w == b"webm") {
            return Some("WebM");
        }
        if scan.windows(8).any(|w| w == b"matroska") {
            return Some("MKV");
        }
        return ext_format.or(Some("MKV"));
    }
    match infer::get(buf) {
        Some(ty) => match ty.mime_type() {
            "video/mp4" => Some(if ext_format == Some("M4V") {
                "M4V"
            } else {
                "MP4"
            }),
            "video/x-m4v" => Some("M4V"),
            "video/quicktime" => Some("MOV"),
            "video/x-matroska" => Some("MKV"),
            "video/webm" => Some("WebM"),
            // Known non-video types keep their own classification.
            _ => None,
        },
        None => ext_format,
    }
}

pub fn detect_video_format(path: &Path) -> Option<&'static str> {
    let head = read_magic_head(path).ok()?;
    detect_video_format_from_bytes(path, head.as_deref())
}

/// Decide once from a bounded header, keeping OOXML out of the archive browser.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FileRoute {
    Paged,
    Viewer(ViewerKind),
    Editor,
}
pub fn file_route(path: &Path) -> FileRoute {
    let Ok(head) = read_magic_head(path) else {
        return FileRoute::Editor;
    };
    // Preview's document bundle types (#435) never dead-end in the editor:
    // PSET printer presets and OFD fixed-layout packages get structured
    // read-only inspection in the pager, and Illustrator files without
    // an embedded PDF stream get a read-only notice there instead of a
    // blank PDF page. PDF-compatible AI (.ai with `%PDF`) keeps the PDF
    // viewer via the classification above.
    if extension_is(path, "pset") || extension_is(path, "ofd") {
        return FileRoute::Paged;
    }
    if extension_is(path, "ai") && head.as_deref().is_some_and(|b| !b.starts_with(b"%PDF")) {
        return FileRoute::Paged;
    }
    let kind = detect_kind_with_head(path, head.as_deref());
    // Comic archives open as pages, not as an archive listing (#635).
    if crate::comics::comic_label(path).is_some() {
        return FileRoute::Viewer(ViewerKind::Image);
    }
    // FictionBook is XML, read by the EPUB surface (#635).
    if crate::fb2::is_fb2(path) {
        return FileRoute::Viewer(ViewerKind::Epub);
    }
    // MusicXML, plain or packed (#667); any other `.xml` stays text and any
    // other `.mxl` package stays an archive.
    if crate::score::detect(path).is_some() {
        return FileRoute::Viewer(ViewerKind::Score);
    }
    // USDZ is ZIP-backed. Never send a model to the generic archive browser.
    if kind == Some(ViewerKind::Model3d) {
        return FileRoute::Viewer(ViewerKind::Model3d);
    }
    let package = matches!(
        kind,
        Some(ViewerKind::Doc | ViewerKind::Sheet | ViewerKind::Slides)
    ) && !matches!(spreadsheet_format_from_extension(path), Some("CSV" | "TSV"));
    if !package
        && head
            .as_deref()
            .is_some_and(|b| crate::pager::is_container(b) || b.starts_with(b"bplist00"))
    {
        // EPUB books are first-class viewer tabs (#475): the same content
        // classification the pager's archive overview applies (`.epub`
        // extension or a `mimetype` member declaring `application/epub+zip`)
        // routes them to the dedicated reading surface, while every other
        // zip container, tarball and binary plist keeps the paged fallback.
        if crate::pager::is_epub_file(path) {
            return FileRoute::Viewer(ViewerKind::Epub);
        }
        return FileRoute::Paged;
    }
    if kind.is_none() && detect_video_format_from_bytes(path, head.as_deref()).is_some() {
        return FileRoute::Viewer(ViewerKind::Video);
    }
    kind.map_or(FileRoute::Editor, FileRoute::Viewer)
}

pub fn detect_kind(path: &Path) -> Option<ViewerKind> {
    let head = read_magic_head(path).ok()?;
    detect_kind_with_head(path, head.as_deref())
}

/// [`detect_kind_from_bytes`], asking a ZIP named like an Office or
/// OpenDocument file for its member list first. Writers order members freely
/// (openpyxl puts `[Content_Types].xml` last), so the head alone cannot tell.
fn detect_kind_with_head(path: &Path, head: Option<&[u8]>) -> Option<ViewerKind> {
    let kind = detect_kind_from_bytes(path, head);
    let named = spreadsheet_format_from_extension(path).is_some()
        || doc_format_from_extension(path).is_some()
        || crate::slides::is_package_path(path);
    if named
        && matches!(
            kind,
            None | Some(ViewerKind::Sheet | ViewerKind::Doc | ViewerKind::Slides)
        )
        && head.is_some_and(|b| b.starts_with(b"PK\x03\x04"))
    {
        return package_kind(path).or(kind);
    }
    kind
}

/// What a ZIP package holds, from its central directory. `None` for a plain
/// archive or one that cannot be read.
fn package_kind(path: &Path) -> Option<ViewerKind> {
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(File::open(path).ok()?)).ok()?;
    // Main parts have conventional names; the folder is what every writer keeps.
    if zip.index_for_name("[Content_Types].xml").is_some() {
        let holds = |folder: &str| zip.file_names().any(|name| name.starts_with(folder));
        if holds("xl/") {
            return Some(ViewerKind::Sheet);
        }
        if holds("word/") {
            return Some(ViewerKind::Doc);
        }
        if holds("ppt/") {
            return Some(ViewerKind::Slides);
        }
    }
    let mut mime = String::new();
    zip.by_name("mimetype")
        .ok()?
        .take(128)
        .read_to_string(&mut mime)
        .ok()?;
    match mime.trim() {
        "application/vnd.oasis.opendocument.spreadsheet" => Some(ViewerKind::Sheet),
        crate::odt::ODT_MIMETYPE => Some(ViewerKind::Doc),
        "application/vnd.oasis.opendocument.presentation" => Some(ViewerKind::Slides),
        _ => None,
    }
}

/// Byte cap for directory-tab content sniffing: magic signatures and text
/// heuristics never need more than this head.
pub const SNIFF_READ_CAP: u64 = 4096;

/// Generic label reported for files with no recognizable content type.
pub const SNIFF_FALLBACK_LABEL: &str = "File";

/// Pure content classifier for extensionless files: deterministic magic-byte
/// precedence via `infer`, then a text/script heuristic. Never touches the
/// filesystem, so it is testable in isolation and safe on any thread.
pub fn sniff_kind_label_from_bytes(bytes: &[u8]) -> &'static str {
    // #431 design/icon/GPU/legacy magic first: these formats carry defined
    // signatures `infer` does not know, and the dedicated check names the
    // subtype instead of a generic "Image".
    if let Some(label) = detect_design_gpu_legacy_magic_format(bytes) {
        return label;
    }
    if let Some(ty) = infer::get(bytes) {
        let label = magic_label(ty.mime_type());
        if label.is_some() {
            return label.unwrap();
        }
        // A matched-but-unlisted type falls through to the text heuristic;
        // binary containers fail it and land on the generic fallback below.
    }
    if !bytes.is_empty() && looks_like_text(bytes) {
        return if bytes.starts_with(b"#!") {
            "Script"
        } else {
            "Text"
        };
    }
    SNIFF_FALLBACK_LABEL
}

/// Deterministic magic-byte precedence for the Kind column.
fn magic_label(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "application/pdf" => "PDF",
        "image/png" => "PNG",
        "image/jpeg" => "JPEG",
        "image/gif" => "GIF",
        "image/webp" => "WebP",
        "image/bmp" => "BMP",
        "image/tiff" => "TIFF",
        "image/heif" => "HEIC",
        "image/avif" => "AVIF",
        "image/vnd.adobe.photoshop" => "PSD",
        "image/vnd.microsoft.icon" => "ICO",
        "image/x-icns" => "ICNS",
        m if m.starts_with("image/") => "Image",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "DOCX",
        "application/vnd.oasis.opendocument.text" => "ODT",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "XLSX",
        "application/vnd.ms-excel" => "XLS",
        "application/zip" => "ZIP",
        "application/gzip" => "GZIP",
        "application/x-tar" => "TAR",
        "application/x-7z-compressed" => "7Z",
        "application/vnd.rar" => "RAR",
        "audio/mpeg" => "MP3",
        "audio/x-wav" => "WAV",
        "audio/x-flac" => "FLAC",
        "audio/ogg" => "OGG",
        "audio/opus" => "OPUS",
        "audio/m4a" => "M4A",
        "audio/aac" => "AAC",
        m if m.starts_with("audio/") => "Audio",
        m if m.starts_with("video/") => "Video",
        "application/x-mach-binary"
        | "application/x-executable"
        | "application/vnd.microsoft.portable-executable" => "Executable",
        "application/wasm" => "WASM",
        _ => return None,
    })
}

/// Text/script heuristic: reject NUL bytes and excessive control bytes, then
/// require UTF-8 (tolerating an incomplete trailing multi-byte sequence
/// truncated at the [`SNIFF_READ_CAP`] boundary).
fn looks_like_text(bytes: &[u8]) -> bool {
    const ALLOWED_CONTROL: &[u8] = &[b'\t', b'\n', b'\r', 0x0b, 0x0c];
    if bytes.contains(&0u8) {
        return false;
    }
    let control = bytes
        .iter()
        .filter(|&&b| b < 0x20 && !ALLOWED_CONTROL.contains(&b) || b == 0x7f)
        .count();
    // More than 2% disallowed control bytes marks binary content.
    if control * 50 > bytes.len() {
        return false;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) if e.error_len().is_none() => true, // truncated tail at the cap
        Err(_) => false,
    }
}

/// Bounded filesystem wrapper around [`sniff_kind_label_from_bytes`]: inspects
/// metadata before opening, reads only regular files, caps the read at
/// [`SNIFF_READ_CAP`] bytes, and returns the generic fallback label on any I/O
/// error or non-regular entry (directories, broken symlinks, FIFOs, sockets,
/// devices).
pub fn sniff_file_kind(path: &Path) -> &'static str {
    let Ok(meta) = std::fs::metadata(path) else {
        return SNIFF_FALLBACK_LABEL;
    };
    if !meta.is_file() {
        return SNIFF_FALLBACK_LABEL;
    }
    let Ok(mut file) = File::open(path) else {
        return SNIFF_FALLBACK_LABEL;
    };
    let mut buf = Vec::with_capacity(SNIFF_READ_CAP as usize);
    let _ = (&mut file).take(SNIFF_READ_CAP).read_to_end(&mut buf);
    let label = sniff_kind_label_from_bytes(&buf);
    if label != SNIFF_FALLBACK_LABEL {
        return label;
    }
    // #431 extension fallback: signature-less or damaged design/icon/GPU/
    // legacy files keep their format label so the Kind column and Inspector
    // stay accurate without content. Deliberately restricted to that set —
    // classic formats keep their content-only behavior.
    path.extension()
        .and_then(|ext| ext.to_str())
        .and_then(design_gpu_legacy_format_from_extension)
        .unwrap_or(label)
}

/// Maximum number of animation frames counted by [`inspect_gif_bytes`] and
/// [`inspect_webp_bytes`] so pathological files stay bounded.
pub const MAX_ANIMATION_PROBE_FRAMES: usize = 10_000;

/// Maximum bytes read from disk when probing GIF/WebP frame metadata.
pub const MAX_ANIMATION_PROBE_BYTES: u64 = 32 * 1024 * 1024;

/// Loop repetition mode for animated GIF/WebP images.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AnimationLoop {
    Infinite,
    Finite(u32),
}

/// Header-only animation and container metadata for animated images.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimationMetadata {
    pub frame_count: usize,
    pub frame_count_capped: bool,
    pub duration_ms: Option<u64>,
    pub loop_mode: Option<AnimationLoop>,
    pub palette_colors: Option<u16>,
    pub lossless: Option<bool>,
    pub has_alpha: Option<bool>,
    pub has_icc: bool,
}

impl AnimationMetadata {
    /// True when the image contains more than one frame.
    pub fn is_animated(&self) -> bool {
        self.frame_count > 1
    }

    /// Human-readable Inspector metadata rows for this container.
    pub fn inspector_rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        let frames_label = if self.frame_count_capped {
            format!("{}+", self.frame_count)
        } else if self.frame_count == 1 {
            "1 (static)".to_owned()
        } else {
            self.frame_count.to_string()
        };
        rows.push(("Frames".into(), frames_label));
        if self.is_animated() {
            if let Some(ms) = self.duration_ms
                && ms > 0
            {
                let label = if ms >= 1000 {
                    format!("{:.2} s", ms as f64 / 1000.0)
                } else {
                    format!("{ms} ms")
                };
                rows.push(("Duration".into(), label));
            }
            if let Some(loop_mode) = self.loop_mode {
                let label = match loop_mode {
                    AnimationLoop::Infinite => "Infinite".to_owned(),
                    AnimationLoop::Finite(1) => "Once".to_owned(),
                    AnimationLoop::Finite(n) => format!("{n} times"),
                };
                rows.push(("Loop".into(), label));
            }
        }
        if let Some(colors) = self.palette_colors {
            rows.push(("Palette".into(), format!("{colors} colors")));
        }
        if let Some(lossless) = self.lossless {
            rows.push((
                "Encoding".into(),
                if lossless { "Lossless" } else { "Lossy" }.into(),
            ));
        }
        if let Some(alpha) = self.has_alpha {
            rows.push(("Alpha".into(), if alpha { "Yes" } else { "No" }.into()));
        }
        if self.has_icc {
            rows.push(("Color Profile".into(), "Embedded ICC".into()));
        }
        rows
    }
}

fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() {
        let len = usize::from(bytes[pos]);
        pos += 1;
        if len == 0 {
            break;
        }
        pos = pos.saturating_add(len).min(bytes.len());
    }
    pos
}

/// Header-only GIF87a/GIF89a parser: counts frames, sums Graphic Control
/// Extension delays, reads NETSCAPE2.0/ANIMEXTS1.0 loop count, global palette
/// size and transparency without decompressing LZW pixel data.
pub fn inspect_gif_bytes(bytes: &[u8]) -> Option<AnimationMetadata> {
    if bytes.len() < 13 || (!bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let packed = bytes[10];
    let has_gct = (packed & 0x80) != 0;
    let gct_entries = 1usize << ((packed & 0x07) + 1);
    let palette_colors = has_gct.then_some(gct_entries as u16);
    let mut pos = 13usize.saturating_add(if has_gct { gct_entries * 3 } else { 0 });
    if pos > bytes.len() {
        return None;
    }

    let mut frame_count = 0usize;
    let mut frame_count_capped = false;
    let mut total_duration_ms = 0u64;
    let mut pending_delay_ms = 0u64;
    let mut has_alpha: Option<bool> = None;
    let mut loop_mode: Option<AnimationLoop> = None;

    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => break, // GIF trailer
            0x21 => {
                // Extension introducer
                if pos + 1 >= bytes.len() {
                    break;
                }
                let label = bytes[pos + 1];
                pos += 2;
                match label {
                    0xF9 => {
                        // Graphic Control Extension: block size 4, flags, delay (u16 LE, 10ms units)
                        if pos + 5 <= bytes.len() && bytes[pos] == 4 {
                            if (bytes[pos + 1] & 0x01) != 0 {
                                has_alpha = Some(true);
                            }
                            let delay_cs = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
                            pending_delay_ms = u64::from(delay_cs) * 10;
                        }
                        pos = skip_gif_sub_blocks(bytes, pos);
                    }
                    0xFF => {
                        // Application Extension
                        if pos + 12 <= bytes.len() && bytes[pos] == 11 {
                            let app = &bytes[pos + 1..pos + 12];
                            let is_loop_ext = app == b"NETSCAPE2.0" || app == b"ANIMEXTS1.0";
                            pos += 12;
                            while pos < bytes.len() {
                                let len = usize::from(bytes[pos]);
                                pos += 1;
                                if len == 0 {
                                    break;
                                }
                                if pos + len > bytes.len() {
                                    pos = bytes.len();
                                    break;
                                }
                                if is_loop_ext && len >= 3 && bytes[pos] == 0x01 {
                                    let count =
                                        u16::from_le_bytes([bytes[pos + 1], bytes[pos + 2]]);
                                    loop_mode = Some(if count == 0 {
                                        AnimationLoop::Infinite
                                    } else {
                                        AnimationLoop::Finite(u32::from(count))
                                    });
                                }
                                pos += len;
                            }
                        } else {
                            pos = skip_gif_sub_blocks(bytes, pos);
                        }
                    }
                    _ => {
                        pos = skip_gif_sub_blocks(bytes, pos);
                    }
                }
            }
            0x2C => {
                // Image Descriptor (9 bytes after introducer)
                if pos + 10 > bytes.len() {
                    break;
                }
                frame_count += 1;
                total_duration_ms = total_duration_ms.saturating_add(pending_delay_ms);
                pending_delay_ms = 0;
                if frame_count >= MAX_ANIMATION_PROBE_FRAMES {
                    frame_count_capped = true;
                    break;
                }
                let lct_packed = bytes[pos + 9];
                pos += 10;
                if (lct_packed & 0x80) != 0 {
                    let lct_len = 3usize * (1usize << ((lct_packed & 0x07) + 1));
                    pos = pos.saturating_add(lct_len);
                }
                if pos >= bytes.len() {
                    break;
                }
                pos += 1; // LZW minimum code size
                pos = skip_gif_sub_blocks(bytes, pos);
            }
            _ => break,
        }
    }

    if frame_count == 0 {
        return None;
    }
    let is_animated = frame_count > 1;
    Some(AnimationMetadata {
        frame_count,
        frame_count_capped,
        duration_ms: is_animated.then_some(total_duration_ms),
        loop_mode: if is_animated {
            Some(loop_mode.unwrap_or(AnimationLoop::Finite(1)))
        } else {
            None
        },
        palette_colors,
        lossless: None,
        has_alpha: Some(has_alpha.unwrap_or(false)),
        has_icc: false,
    })
}

/// Header-only RIFF/WebP parser: inspects `VP8 `, `VP8L`, `VP8X`, `ANIM`, and
/// `ANMF` chunks to report frame count, duration, loop mode, lossy/lossless
/// encoding, alpha presence and embedded ICC profile without decoding pixels.
pub fn inspect_webp_bytes(bytes: &[u8]) -> Option<AnimationMetadata> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let mut pos = 12usize;
    let mut frame_count = 0usize;
    let mut frame_count_capped = false;
    let mut total_duration_ms = 0u64;
    let mut loop_mode: Option<AnimationLoop> = None;
    let mut lossless: Option<bool> = None;
    let mut saw_lossy = false;
    let mut saw_lossless = false;
    let mut has_alpha: Option<bool> = None;
    let mut has_icc = false;

    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(chunk_len).min(bytes.len());
        let data = &bytes[data_start..data_end];

        match fourcc {
            b"VP8 " => {
                if frame_count == 0 {
                    frame_count = 1;
                }
                lossless = Some(false);
                has_alpha.get_or_insert(false);
            }
            b"VP8L" => {
                if frame_count == 0 {
                    frame_count = 1;
                }
                lossless = Some(true);
                if data.len() >= 5 && data[0] == 0x2F {
                    has_alpha = Some((data[4] & 0x10) != 0);
                }
            }
            b"VP8X" => {
                if !data.is_empty() {
                    let flags = data[0];
                    if (flags & 0x20) != 0 {
                        has_icc = true;
                    }
                    has_alpha = Some((flags & 0x10) != 0);
                }
            }
            b"ANIM" => {
                if data.len() >= 6 {
                    let loops = u16::from_le_bytes([data[4], data[5]]);
                    loop_mode = Some(if loops == 0 {
                        AnimationLoop::Infinite
                    } else {
                        AnimationLoop::Finite(u32::from(loops))
                    });
                }
            }
            b"ANMF" => {
                frame_count += 1;
                if data.len() >= 16 {
                    let dur = u32::from(data[12])
                        | (u32::from(data[13]) << 8)
                        | (u32::from(data[14]) << 16);
                    total_duration_ms = total_duration_ms.saturating_add(u64::from(dur));
                    if data.len() >= 20 {
                        match &data[16..20] {
                            b"VP8L" => saw_lossless = true,
                            b"VP8 " | b"ALPH" => saw_lossy = true,
                            _ => {}
                        }
                    }
                }
                if frame_count >= MAX_ANIMATION_PROBE_FRAMES {
                    frame_count_capped = true;
                    break;
                }
            }
            _ => {}
        }

        let next = data_start
            .saturating_add(chunk_len)
            .saturating_add(chunk_len & 1);
        if next <= pos || next > bytes.len() {
            break;
        }
        pos = next;
    }

    if frame_count == 0 {
        return None;
    }
    let resolved_lossless = if frame_count > 1 {
        match (saw_lossless, saw_lossy) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => lossless,
        }
    } else {
        lossless
    };
    Some(AnimationMetadata {
        frame_count,
        frame_count_capped,
        duration_ms: (frame_count > 1).then_some(total_duration_ms),
        loop_mode: if frame_count > 1 { loop_mode } else { None },
        palette_colors: None,
        lossless: resolved_lossless,
        has_alpha,
        has_icc,
    })
}

/// The APNG animation control of a PNG (`acTL`): declared frame and play
/// counts. `None` for a PNG without the chunk. The inspector probe and the
/// overwrite gate both read this, so they cannot disagree.
pub(crate) fn apng_control(bytes: &[u8]) -> Option<(u32, u32)> {
    let word = |data: &[u8], at: usize| {
        data.get(at..at + 4)
            .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    png_chunks(bytes)
        .take_while(|(kind, _)| *kind != b"IDAT")
        .find(|(kind, _)| *kind == b"acTL")
        .map(|(_, data)| (word(data, 0), word(data, 4)))
}

/// `(type, data)` of each PNG chunk; a truncated chunk yields what is there.
fn png_chunks(bytes: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut rest = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n").unwrap_or_default();
    std::iter::from_fn(move || {
        let (header, body) = rest.split_at_checked(8)?;
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let data = &body[..length.min(body.len())];
        rest = body.get(length.saturating_add(4)..).unwrap_or_default();
        Some((&header[4..], data))
    })
}

/// Header-only APNG parser: frame and loop counts from `acTL`, total duration
/// from each `fcTL` delay. `None` for a still PNG.
pub fn inspect_apng_bytes(bytes: &[u8]) -> Option<AnimationMetadata> {
    let (declared, plays) = apng_control(bytes)?;
    let frame_count = (declared as usize).min(MAX_ANIMATION_PROBE_FRAMES);
    if frame_count == 0 {
        return None;
    }
    let mut duration_ms = 0u64;
    let mut has_alpha = false;
    for (kind, data) in png_chunks(bytes) {
        match kind {
            // Color types 4 and 6 carry alpha; `tRNS` adds it to the rest.
            b"IHDR" => has_alpha = data.get(9).is_some_and(|t| matches!(t, 4 | 6)),
            b"tRNS" => has_alpha = true,
            b"fcTL" if data.len() >= 24 => {
                let numerator = u64::from(u16::from_be_bytes([data[20], data[21]]));
                let denominator = match u16::from_be_bytes([data[22], data[23]]) {
                    0 => 100,
                    d => u64::from(d),
                };
                duration_ms = duration_ms.saturating_add(numerator * 1000 / denominator);
            }
            _ => {}
        }
    }
    let animated = frame_count > 1;
    Some(AnimationMetadata {
        frame_count,
        frame_count_capped: declared as usize > frame_count,
        duration_ms: animated.then_some(duration_ms),
        loop_mode: animated.then_some(match plays {
            0 => AnimationLoop::Infinite,
            n => AnimationLoop::Finite(n),
        }),
        palette_colors: None,
        lossless: None,
        has_alpha: Some(has_alpha),
        has_icc: false,
    })
}

const PNG_CONTROL_PROBE_BYTES: u64 = 1024 * 1024;

/// The bytes an animation probe needs: nothing past the magic for a format
/// that cannot animate, so a folder of large JPEGs stays cheap.
fn read_animation_candidate(mut file: impl Read) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    (&mut file).take(12).read_to_end(&mut buf).ok()?;
    let png = buf.starts_with(b"\x89PNG");
    let animatable = png
        || buf.starts_with(b"GIF8")
        || (buf.starts_with(b"RIFF") && buf.get(8..12) == Some(b"WEBP"))
        || buf.get(4..8) == Some(b"ftyp");
    if !animatable {
        return None;
    }
    // Still PNGs are the common case and this runs on every applicability
    // check: `acTL` precedes the pixels, so the head settles it.
    (&mut file)
        .take(PNG_CONTROL_PROBE_BYTES - buf.len() as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if png && apng_control(&buf).is_none() {
        return None;
    }
    (&mut file)
        .take(MAX_ANIMATION_PROBE_BYTES - PNG_CONTROL_PROBE_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    Some(buf)
}

/// Bounded filesystem probe for GIF, WebP, APNG and HEIF/AVIF sequence
/// animation metadata.
pub fn inspect_image_animation(path: &Path) -> Option<AnimationMetadata> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let buf = read_animation_candidate(&mut file)?;
    if buf.starts_with(b"GIF87a") || buf.starts_with(b"GIF89a") {
        inspect_gif_bytes(&buf)
    } else if buf.len() >= 12 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
        inspect_webp_bytes(&buf)
    } else if buf.starts_with(b"\x89PNG") {
        inspect_apng_bytes(&buf)
    } else if buf.len() >= 12 && &buf[4..8] == b"ftyp" {
        crate::animation::inspect_sequence(path)
    } else {
        None
    }
}

/// Maximum SVG bytes parsed by [`inspect_svg`].
pub const MAX_SVG_INSPECT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum XML elements counted in one SVG inspection pass.
const MAX_SVG_ELEMENTS: usize = 100_000;

/// XML parse error location for malformed SVG source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvgXmlError {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

/// Pure static inspection summary of an SVG XML document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SvgInfo {
    pub view_box: Option<String>,
    pub width: Option<String>,
    pub height: Option<String>,
    pub element_count: usize,
    pub element_count_capped: bool,
    pub has_scripts: bool,
    pub external_refs: Vec<String>,
    pub xml_error: Option<SvgXmlError>,
}

impl SvgInfo {
    /// Human-readable Inspector rows for this SVG document.
    pub fn inspector_rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        if let Some(err) = &self.xml_error {
            rows.push((
                "XML Error".into(),
                format!("Line {}, col {}: {}", err.line, err.col, err.message),
            ));
            return rows;
        }
        if let Some(vb) = &self.view_box {
            rows.push(("viewBox".into(), vb.clone()));
        }
        match (&self.width, &self.height) {
            (Some(w), Some(h)) => rows.push(("Intrinsic Size".into(), format!("{w} × {h}"))),
            (Some(w), None) => rows.push(("Intrinsic Width".into(), w.clone())),
            (None, Some(h)) => rows.push(("Intrinsic Height".into(), h.clone())),
            (None, None) => {}
        }
        let elements = if self.element_count_capped {
            format!("{}+", self.element_count)
        } else {
            self.element_count.to_string()
        };
        rows.push(("Elements".into(), elements));
        if self.has_scripts {
            rows.push(("Scripts".into(), "Disabled in safe preview".into()));
        }
        if !self.external_refs.is_empty() {
            rows.push((
                "External Refs".into(),
                format!("{} omitted (offline preview)", self.external_refs.len()),
            ));
        }
        rows
    }
}

fn is_external_uri(value: &str) -> bool {
    let v = value.trim();
    v.len() >= 4
        && (v
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || v.get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            || v.starts_with("//")
            || v.get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("file://")))
}

fn push_external_ref(refs: &mut Vec<String>, candidate: &str) {
    const CAP: usize = 32;
    let trimmed = candidate.trim();
    if refs.len() < CAP && !trimmed.is_empty() && !refs.iter().any(|existing| existing == trimmed) {
        refs.push(trimmed.to_owned());
    }
}

fn scan_css_external_urls(text: &str, refs: &mut Vec<String>) {
    let lower = text.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("url(") {
        let start = search_from + rel + 4;
        let rest = &text[start..];
        if let Some(close) = rest.find(')') {
            let inner = rest[..close].trim().trim_matches(|c| c == '"' || c == '\'');
            if is_external_uri(inner) {
                push_external_ref(refs, inner);
            }
            search_from = start + close + 1;
        } else {
            break;
        }
    }
}

/// Inspect an SVG string without executing scripts or fetching external URLs.
pub fn inspect_svg(text: &str) -> SvgInfo {
    if text.len() > MAX_SVG_INSPECT_BYTES {
        return SvgInfo {
            xml_error: Some(SvgXmlError {
                line: 1,
                col: 1,
                message: "SVG exceeds 4 MiB inspection limit".into(),
            }),
            ..SvgInfo::default()
        };
    }
    let doc = match roxmltree::Document::parse(text) {
        Ok(doc) => doc,
        Err(err) => {
            let pos = err.pos();
            return SvgInfo {
                xml_error: Some(SvgXmlError {
                    line: pos.row as usize,
                    col: pos.col as usize,
                    message: err.to_string(),
                }),
                ..SvgInfo::default()
            };
        }
    };

    let root = doc.root_element();
    let mut info = SvgInfo {
        view_box: root
            .attribute("viewBox")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        width: root
            .attribute("width")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        height: root
            .attribute("height")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        ..SvgInfo::default()
    };

    for node in doc.descendants().filter(|n| n.is_element()) {
        if info.element_count >= MAX_SVG_ELEMENTS {
            info.element_count_capped = true;
            break;
        }
        info.element_count += 1;
        let tag = node.tag_name().name();
        if tag.eq_ignore_ascii_case("script") {
            info.has_scripts = true;
        }
        if tag.eq_ignore_ascii_case("style")
            && let Some(css) = node.text()
        {
            scan_css_external_urls(css, &mut info.external_refs);
        }
        for attr in node.attributes() {
            let name = attr.name();
            let value = attr.value();
            if name.len() > 2 && name[..2].eq_ignore_ascii_case("on") {
                info.has_scripts = true;
            }
            if name.eq_ignore_ascii_case("href") {
                if is_external_uri(value) {
                    push_external_ref(&mut info.external_refs, value);
                } else if value
                    .trim()
                    .get(..11)
                    .is_some_and(|p| p.eq_ignore_ascii_case("javascript:"))
                {
                    info.has_scripts = true;
                }
            } else if value.contains("url(") || value.contains("URL(") {
                scan_css_external_urls(value, &mut info.external_refs);
            }
        }
    }

    info
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const PNG_HEAD: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    const JPEG_HEAD: &[u8] = b"\xFF\xD8\xFF\xE0\x00\x10JFIF\x00\x01";
    const GIF_HEAD: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00";
    const WEBP_HEAD: &[u8] = b"RIFF\x24\x00\x00\x00WEBPVP8 ";
    const BMP_HEAD: &[u8] = b"BM\x36\x00\x00\x00\x00\x00\x00\x00";
    const TIFF_LE_HEAD: &[u8] = b"II\x2A\x00\x08\x00\x00\x00\x01\x00\x00\x01";
    const PDF_HEAD: &[u8] = b"%PDF-1.7\n1 0 obj\n";
    // Minimal ISO-BMFF ftyp boxes for HEIC (`ftypheic`) and AVIF (`ftypavif`).
    const HEIC_HEAD: &[u8] = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00heicmif1";
    const AVIF_HEAD: &[u8] = b"\x00\x00\x00\x18ftypavif\x00\x00\x00\x00avifmif1";
    const HEIF_MIF1_HEAD: &[u8] = b"\x00\x00\x00\x18ftypmif1\x00\x00\x00\x00mif1heif";
    // Minimal zip-based OOXML spreadsheet (one sheet, `xl/` entries) so `infer`
    // classifies it as xlsx rather than a generic zip.
    const XLSX_B64: &str = concat!(
        "UEsDBBQAAAAIAPlkk13FLx19AAEAAC4CAAATAAAAW0NvbnRlbnRfVHlwZXNdLnhtbK2RzU7DMBCE7zyF5WsVO+WAEErSQ4EjcCgP",
        "sDibxIr/5HVL+vY4aeGAClw4reyZ2W9kV5vJGnbASNq7mq9FyRk65Vvt+pq/7h6LW84ogWvBeIc1PyLxTXNV7Y4BieWwo5oPKYU7",
        "KUkNaIGED+iy0vloIeVj7GUANUKP8rosb6TyLqFLRZp38Ka6xw72JrGHKV+fikQ0xNn2ZJxZNYcQjFaQsi4Prv1GKc4EkZOLhwYd",
        "aJUNXF4kzMrPgHPuOb9M1C2yF4jpCWx2ycnIdx/HN+9H8fuSCy1912mFrVd7myOCQkRoaUBM1ohlCgvarf7mL2aSy1j/c5Gv/Z89",
        "5PLdzQdQSwMEFAAAAAgA+WSTXQZZx4KxAAAAKAEAAAsAAABfcmVscy8ucmVsc43PsQ6CMBAG4N2naG6XgoMxhsJiTFgNPkBtj0KA",
        "XtNWhbe3oxoHx8v99/25sl7miT3Qh4GsgCLLgaFVpAdrBFzb8/YALERptZzIooAVA9TVprzgJGO6Cf3gAkuIDQL6GN2R86B6nGXI",
        "yKFNm478LGMaveFOqlEa5Ls833P/bkD1YbJGC/CNLoC1q8N/bOq6QeGJ1H1GG39UfCWSLL3BKGCZ+JP8eCMas4QCr0r+8WD1AlBL",
        "AwQUAAAACAD5ZJNdi5CBIr4AAAAbAQAADwAAAHhsL3dvcmtib29rLnhtbI2Py24CMQxF9/2KyHvIwKKqRjODkBAS+/IB7sRDIhI7",
        "itMHf9+0lH1Xfuke3zvsvlI0H1Q0CI+wWXdgiGdxgS8jnF+PqxcwWpEdRmEa4UYKu+lp+JRyfRO5mqZnHcHXmntrdfaUUNeSidtl",
        "kZKwtrFcrOZC6NQT1RTttuuebcLAcCf05T8MWZYw00Hm90Rc75BCEWtzrz5khWn4/aB/1TCm5nofs8cW5Gd1ci0nmNKH1pST24Cd",
        "BvtQ2Uew6RtQSwMEFAAAAAgA+WSTXZpvPHy1AAAAKQEAABoAAAB4bC9fcmVscy93b3JrYm9vay54bWwucmVsc43PzQrCMAwH8LtP",
        "UXJ32TyIyLpdRNhV5gOULvtgW1ua+rG3t3gQBx48heRPfiF5+ZwncSfPgzUSsiQFQUbbZjCdhGt93h5AcFCmUZM1JGEhhrLY5Bea",
        "VIg73A+ORUQMS+hDcEdE1j3NihPryMSktX5WIba+Q6f0qDrCXZru0X8bUKxMUTUSfNVkIOrF0T+2bdtB08nq20wm/DiBD+tH7olC",
        "RJXvKEj4jBjfJUuiCljkuPqweAFQSwMEFAAAAAgA+WSTXbqQCTe9AAAAAQEAABgAAAB4bC93b3Jrc2hlZXRzL3NoZWV0MS54bWxN",
        "js1qwzAMx+97CqN7q7SMMobtslFG790ewCRaY2rLwRJp9/ZzujF2EdJP/D/s/paTmalKLOxgs+7AEPdliHx28PH+tnoCIxp4CKkw",
        "Ofgigb1/sNdSLzISqWkGLA5G1ekZUfqRcpB1mYjb57PUHLSd9YwyVQrDXZQTbrtuhzlEBm/v7BA0eFvL1dRWpNF+WV42YNRB5BSZ",
        "Tlobj+Kt+iOlVCyqt7gA7H8Fr4t09o9bi/MPxubZ5r8Q/GvvvwFQSwECFAMUAAAACAD5ZJNdxS8dfQABAAAuAgAAEwAAAAAAAAAA",
        "AAAAgAEAAAAAW0NvbnRlbnRfVHlwZXNdLnhtbFBLAQIUAxQAAAAIAPlkk10GWceCsQAAACgBAAALAAAAAAAAAAAAAACAATEBAABf",
        "cmVscy8ucmVsc1BLAQIUAxQAAAAIAPlkk12LkIEivgAAABsBAAAPAAAAAAAAAAAAAACAAQsCAAB4bC93b3JrYm9vay54bWxQSwEC",
        "FAMUAAAACAD5ZJNdmm88fLUAAAApAQAAGgAAAAAAAAAAAAAAgAH2AgAAeGwvX3JlbHMvd29ya2Jvb2sueG1sLnJlbHNQSwECFAMU",
        "AAAACAD5ZJNdupAJN70AAAABAQAAGAAAAAAAAAAAAAAAgAHjAwAAeGwvd29ya3NoZWV0cy9zaGVldDEueG1sUEsFBgAAAAAFAAUA",
        "RQEAANYEAAAAAA=="
    );

    fn xlsx_head() -> Vec<u8> {
        fn value(byte: u8) -> u32 {
            match byte {
                b'A'..=b'Z' => (byte - b'A') as u32,
                b'a'..=b'z' => (byte - b'a' + 26) as u32,
                b'0'..=b'9' => (byte - b'0' + 52) as u32,
                b'+' => 62,
                b'/' => 63,
                _ => 0, // '=' padding
            }
        }
        let compact: Vec<u8> = XLSX_B64
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        let mut out = Vec::with_capacity(compact.len() / 4 * 3);
        for chunk in compact.chunks(4) {
            let n: u32 = chunk
                .iter()
                .enumerate()
                .fold(0, |acc, (i, &b)| acc | (value(b) << (18 - 6 * i)));
            let produced = match chunk.len() {
                4 if chunk[2] == b'=' => 1,
                4 if chunk[3] == b'=' => 2,
                _ => 3,
            };
            out.extend_from_slice(&n.to_be_bytes()[(4 - produced)..]);
        }
        out
    }

    #[test]
    fn detects_all_v1_image_formats() {
        let cases: &[(&str, &[u8], &str)] = &[
            ("sample.png", PNG_HEAD, "PNG"),
            ("sample.JPG", JPEG_HEAD, "JPEG"),
            ("sample.jpeg", JPEG_HEAD, "JPEG"),
            ("anim.webp", WEBP_HEAD, "WebP"),
            ("anim.gif", GIF_HEAD, "GIF"),
            ("bitmap.bmp", BMP_HEAD, "BMP"),
            ("scan.tiff", TIFF_LE_HEAD, "TIFF"),
            ("scan.tif", TIFF_LE_HEAD, "TIFF"),
            (
                "vector.svg",
                b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
                "SVG",
            ),
            (
                "xml_header.svg",
                b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><svg/>",
                "SVG",
            ),
            ("iphone.heic", HEIC_HEAD, "HEIC"),
            ("photo.HEIF", HEIC_HEAD, "HEIF"),
            ("modern.avif", AVIF_HEAD, "AVIF"),
            ("compat.heif", HEIF_MIF1_HEAD, "HEIF"),
        ];
        for (name, bytes, expected_fmt) in cases {
            let path = Path::new(name);
            assert_eq!(
                detect_image_format_from_bytes(path, Some(bytes)),
                Some(*expected_fmt),
                "failed for {name}"
            );
        }
    }

    #[test]
    fn magic_bytes_override_misnamed_files_and_reject_non_v1_types() {
        // PNG bytes named .txt or .jpg still classify as Image (PNG).
        assert_eq!(
            detect_image_format_from_bytes(Path::new("notes.txt"), Some(PNG_HEAD)),
            Some("PNG")
        );
        assert_eq!(
            detect_image_format_from_bytes(Path::new("misnamed.jpg"), Some(PNG_HEAD)),
            Some("PNG")
        );

        // HEIC/HEIF/AVIF classify as images even when misnamed; PDF maps to None.
        assert_eq!(
            detect_image_format_from_bytes(Path::new("photo.heic"), Some(HEIC_HEAD)),
            Some("HEIC")
        );
        assert_eq!(
            detect_image_format_from_bytes(Path::new("fake.jpg"), Some(HEIC_HEAD)),
            Some("HEIC")
        );
        assert_eq!(
            detect_image_format_from_bytes(Path::new("fake.png"), Some(AVIF_HEAD)),
            Some("AVIF")
        );
        assert_eq!(
            detect_image_format_from_bytes(Path::new("report.pdf"), Some(PDF_HEAD)),
            None
        );
        assert_eq!(
            detect_image_format_from_bytes(Path::new("fake.png"), Some(PDF_HEAD)),
            None
        );

        // Plain XML is not classified as SVG unless it has .svg extension.
        assert_eq!(
            detect_image_format_from_bytes(
                Path::new("pom.xml"),
                Some(b"<?xml version=\"1.0\"?><project/>")
            ),
            None
        );

        // Corrupt bytes with an image extension still classify as Image so the viewer renders its error card.
        assert_eq!(
            detect_image_format_from_bytes(Path::new("corrupt.png"), Some(b"not-a-valid-header")),
            Some("PNG")
        );
        // Unknown binary with non-image extension stays None (existing pager path).
        assert_eq!(
            detect_image_format_from_bytes(Path::new("blob.bin"), Some(&[0x00, 0x01, 0x02, 0xff])),
            None
        );
    }

    #[test]
    fn detect_kind_reads_disk_files_correctly() {
        let dir = std::env::temp_dir().join(format!("omni-viewer-detect-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let misnamed_png = dir.join("actually-png.dat");
        std::fs::write(&misnamed_png, PNG_HEAD).unwrap();
        assert_eq!(detect_kind(&misnamed_png), Some(ViewerKind::Image));
        assert_eq!(detect_image_format(&misnamed_png), Some("PNG"));

        let pdf_as_png = dir.join("not-png.png");
        std::fs::write(&pdf_as_png, PDF_HEAD).unwrap();
        assert_eq!(detect_image_format(&pdf_as_png), None);
        assert_eq!(detect_kind(&pdf_as_png), Some(ViewerKind::Pdf));

        let png_as_pdf = dir.join("not-pdf.pdf");
        std::fs::write(&png_as_pdf, PNG_HEAD).unwrap();
        assert_eq!(detect_kind(&png_as_pdf), Some(ViewerKind::Image));

        let real_pdf = dir.join("manual.PDF");
        std::fs::write(&real_pdf, PDF_HEAD).unwrap();
        assert_eq!(detect_kind(&real_pdf), Some(ViewerKind::Pdf));

        let corrupt_pdf = dir.join("corrupt.pdf");
        std::fs::write(&corrupt_pdf, b"broken-pdf-bytes").unwrap();
        assert_eq!(detect_kind(&corrupt_pdf), Some(ViewerKind::Pdf));

        let heic_as_pdf = dir.join("fake.pdf");
        std::fs::write(&heic_as_pdf, HEIC_HEAD).unwrap();
        assert_eq!(detect_kind(&heic_as_pdf), Some(ViewerKind::Image));

        let heic = dir.join("iphone.heic");
        std::fs::write(&heic, HEIC_HEAD).unwrap();
        assert_eq!(detect_kind(&heic), Some(ViewerKind::Image));

        let avif = dir.join("photo.avif");
        std::fs::write(&avif, AVIF_HEAD).unwrap();
        assert_eq!(detect_kind(&avif), Some(ViewerKind::Image));
        assert_eq!(detect_image_format(&avif), Some("AVIF"));

        let corrupt_heic = dir.join("damaged.heic");
        std::fs::write(&corrupt_heic, b"not-a-heic").unwrap();
        assert_eq!(detect_kind(&corrupt_heic), Some(ViewerKind::Image));

        let svg = dir.join("icon.svg");
        std::fs::write(&svg, b"<?xml version=\"1.0\"?><svg viewBox=\"0 0 8 8\"/>").unwrap();
        assert_eq!(detect_kind(&svg), Some(ViewerKind::Image));

        let corrupt = dir.join("broken.webp");
        std::fs::write(&corrupt, b"corrupt").unwrap();
        assert_eq!(detect_kind(&corrupt), Some(ViewerKind::Image));

        // Zip-based xlsx magic classifies as Sheet even under misnamed extensions.
        let head = xlsx_head();
        std::fs::write(dir.join("book.xlsx"), &head).unwrap();
        std::fs::write(dir.join("book.dat"), &head).unwrap();
        assert_eq!(detect_kind(&dir.join("book.xlsx")), Some(ViewerKind::Sheet));
        assert_eq!(detect_kind(&dir.join("book.dat")), Some(ViewerKind::Sheet));

        // Generic zip content that is not a spreadsheet overrides the .xlsx
        // extension instead of opening a broken viewer tab.
        let zip_as_xlsx = dir.join("fake.xlsx");
        std::fs::write(&zip_as_xlsx, b"PK\x03\x04 placeholder-not-xlsx").unwrap();
        assert_eq!(detect_kind(&zip_as_xlsx), None);

        // Corrupt bytes with a spreadsheet extension still classify as Sheet so
        // the viewer renders its error card.
        let corrupt_sheet = dir.join("damaged.xlsx");
        std::fs::write(&corrupt_sheet, b"not-a-spreadsheet").unwrap();
        assert_eq!(detect_kind(&corrupt_sheet), Some(ViewerKind::Sheet));

        // Extension fallback keeps restored tabs' kinds when bytes are missing.
        assert_eq!(
            detect_kind(&PathBuf::from("/nonexistent/restored.xlsx")),
            Some(ViewerKind::Sheet)
        );
        assert_eq!(
            detect_kind(&PathBuf::from("/nonexistent/restored.XLS")),
            Some(ViewerKind::Sheet)
        );

        assert_eq!(detect_kind(&dir), None);
        // Nonexistent path falls back to extension so restored tabs keep their kind.
        assert_eq!(
            detect_kind(&PathBuf::from("/nonexistent/restored.gif")),
            Some(ViewerKind::Image)
        );
        assert_eq!(
            detect_kind(&PathBuf::from("/nonexistent/restored.pdf")),
            Some(ViewerKind::Pdf)
        );
        // Markdown classifies by extension only, missing file included.
        assert_eq!(
            detect_kind(&PathBuf::from("/nonexistent/notes.md")),
            Some(ViewerKind::Markdown)
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdf_detection_fit_width_and_media_state_roundtrip() {
        // PDF magic wins regardless of extension (.pdf, .png, .txt).
        assert_eq!(
            detect_kind_from_bytes(Path::new("paper.pdf"), Some(PDF_HEAD)),
            Some(ViewerKind::Pdf)
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("misnamed.png"), Some(PDF_HEAD)),
            Some(ViewerKind::Pdf)
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("notes.txt"), Some(PDF_HEAD)),
            Some(ViewerKind::Pdf)
        );
        // Image magic misnamed .pdf classifies as Image.
        assert_eq!(
            detect_kind_from_bytes(Path::new("scan.pdf"), Some(JPEG_HEAD)),
            Some(ViewerKind::Image)
        );
        // Corrupt/empty .pdf falls back to Pdf so the PDF viewer shows its error card.
        assert_eq!(
            detect_kind_from_bytes(Path::new("empty.pdf"), Some(b"")),
            Some(ViewerKind::Pdf)
        );

        // Fit-width scale never upscales past 1.0 and shrinks wider pages to viewport width.
        let z = ZoomState::default();
        assert_eq!(z.effective_width_scale(612.0, 900.0), 1.0);
        assert!((z.effective_width_scale(800.0, 600.0) - 0.75).abs() < 1e-9);
        assert_eq!(ZoomState::fit_width_scale(0.0, 600.0), 1.0);

        // MediaState::Pdf serde defaults & validation.
        let default_pdf = MediaState::for_kind(ViewerKind::Pdf);
        assert_eq!(default_pdf.kind(), ViewerKind::Pdf);
        assert!(default_pdf.is_valid());
        assert_eq!(
            default_pdf,
            MediaState::Pdf {
                zoom: ZoomState::default(),
                page: 0,
                layout: Default::default(),
                dark_appearance: false,
                logical_pages: true,
                bookmarks: Vec::new(),
            }
        );

        let minimal: MediaState = serde_json::from_str(r#"{"kind":"pdf"}"#).unwrap();
        assert_eq!(minimal, default_pdf);

        let with_stale_page: MediaState =
            serde_json::from_str(r#"{"kind":"pdf","page":999999}"#).unwrap();
        assert!(with_stale_page.is_valid());
        assert_eq!(
            with_stale_page,
            MediaState::Pdf {
                zoom: ZoomState::default(),
                page: 999999,
                layout: Default::default(),
                dark_appearance: false,
                logical_pages: true,
                bookmarks: Vec::new(),
            }
        );

        // MediaState::Sheet serde defaults & validation.
        let default_sheet = MediaState::for_kind(ViewerKind::Sheet);
        assert_eq!(default_sheet.kind(), ViewerKind::Sheet);
        assert!(default_sheet.is_valid());
        assert_eq!(
            default_sheet,
            MediaState::Sheet {
                sheet: 0,
                zoom: ZoomState::default()
            }
        );

        let minimal_sheet: MediaState = serde_json::from_str(r#"{"kind":"sheet"}"#).unwrap();
        assert_eq!(minimal_sheet, default_sheet);

        // Stale sheet indices from old sessions stay valid; viewers clamp on load.
        let with_stale_sheet: MediaState =
            serde_json::from_str(r#"{"kind":"sheet","sheet":424242}"#).unwrap();
        assert!(with_stale_sheet.is_valid());
        assert_eq!(
            with_stale_sheet,
            MediaState::Sheet {
                sheet: 424242,
                zoom: ZoomState::default()
            }
        );

        let roundtrip: MediaState =
            serde_json::from_str(&serde_json::to_string(&with_stale_sheet).unwrap()).unwrap();
        assert_eq!(roundtrip, with_stale_sheet);
    }

    #[test]
    fn zoom_to_rect_fills_the_viewport_and_centers_the_rect() {
        let mut z = ZoomState::default();
        // A 400x400 image in a 100x100 viewport: zooming to a 100x50 rect
        // scales to fill its taller axis (100/50 = 1) and pans so the
        // rect's center sits at the viewport's center.
        z.zoom_to_rect(100.0, 100.0, 100.0, 50.0, 400.0, 400.0, 100.0, 100.0);
        let (x, y, w, _h) = z.displayed_rect(400.0, 400.0, 100.0, 100.0);
        assert!(
            (w - 400.0).abs() < 1e-9,
            "scale is 1: the whole 400px image"
        );
        // The selection's center (150, 125) lands on the viewport center.
        assert!((x + 150.0 - 50.0).abs() < 1e-9);
        assert!((y + 125.0 - 50.0).abs() < 1e-9);

        // Degenerate rects leave the zoom state alone.
        let mut untouched = ZoomState::default();
        untouched.zoom_to_rect(5.0, 5.0, 0.0, 50.0, 400.0, 400.0, 100.0, 100.0);
        assert_eq!(untouched, ZoomState::default());
    }

    #[test]
    fn fit_page_scale_fits_whole_page_and_never_upscales() {
        // Exact fit at 100% when page equals viewport.
        assert!((ZoomState::fit_scale(612.0, 792.0, 612.0, 792.0) - 1.0).abs() < 1e-9);
        // Width-constrained: 1224-wide page in a 612-wide viewport.
        assert!((ZoomState::fit_scale(1224.0, 792.0, 612.0, 1000.0) - 0.5).abs() < 1e-9);
        // Height-constrained: 1584-tall page in a 792-tall viewport.
        assert!((ZoomState::fit_scale(612.0, 1584.0, 1000.0, 792.0) - 0.5).abs() < 1e-9);
        // Small page in a large viewport never upscales past 100%.
        assert_eq!(ZoomState::fit_scale(612.0, 792.0, 5000.0, 6000.0), 1.0);
        // Degenerate inputs fall back to 1.0.
        assert_eq!(ZoomState::fit_scale(0.0, 792.0, 500.0, 600.0), 1.0);
        assert_eq!(ZoomState::fit_scale(612.0, 792.0, -1.0, 600.0), 1.0);
        assert_eq!(ZoomState::fit_scale(612.0, f64::NAN, 500.0, 600.0), 1.0);
    }

    #[test]
    fn fit_page_mode_transitions_and_serde_back_compat() {
        // Default is Fit Width, not Fit Page.
        let mut z = ZoomState::default();
        assert!(z.is_fit());
        assert!(!z.is_fit_page());

        // Entering Fit Page clears any explicit scale.
        z.set_scale(2.5);
        assert!(!z.is_fit());
        z.set_fit_page();
        assert!(z.is_fit());
        assert!(z.is_fit_page());
        assert_eq!(z.scale, None);

        // Explicit zoom or reset drops Fit Page back to Fit Width.
        z.set_actual_size();
        assert!(!z.is_fit_page());
        z.set_fit_page();
        z.reset_fit();
        assert!(z.is_fit());
        assert!(!z.is_fit_page());

        // Legacy payloads from before FitPage existed (no `fit_page` field)
        // deserialize as Fit Width.
        let legacy: ZoomState =
            serde_json::from_str(r#"{"scale":null,"pan_x":0.0,"pan_y":0.0}"#).unwrap();
        assert_eq!(legacy, ZoomState::default());
        assert!(!legacy.is_fit_page());

        // Fit Page round-trips through the persisted representation.
        let fit_page = ZoomState {
            scale: None,
            fit_page: true,
            pan_x: 0.0,
            pan_y: 0.0,
        };
        let roundtrip: ZoomState =
            serde_json::from_str(&serde_json::to_string(&fit_page).unwrap()).unwrap();
        assert_eq!(roundtrip, fit_page);
        assert!(roundtrip.is_fit_page());

        // Legacy persisted MediaState::Pdf payloads restore cleanly on existing databases.
        let legacy_pdf: MediaState = serde_json::from_str(
            r#"{"kind":"pdf","zoom":{"scale":null,"pan_x":0.0,"pan_y":0.0},"page":2}"#,
        )
        .unwrap();
        assert_eq!(
            legacy_pdf,
            MediaState::Pdf {
                zoom: ZoomState::default(),
                page: 2,
                layout: Default::default(),
                dark_appearance: false,
                logical_pages: true,
                bookmarks: Vec::new(),
            }
        );
        assert!(legacy_pdf.is_valid());

        // Score tabs saved before #668 held no reading state.
        let score: MediaState = serde_json::from_str(r#"{"kind":"score"}"#).unwrap();
        assert_eq!(score, MediaState::for_kind(ViewerKind::Score));
        assert!(score.is_valid());
        let score = MediaState::Score {
            zoom: fit_page,
            page: 4,
            layout: crate::pdf_reading::PdfLayoutMode::TwoPages,
        };
        let restored: MediaState =
            serde_json::from_str(&serde_json::to_string(&score).unwrap()).unwrap();
        assert_eq!(restored, score);

        // A Fit Page MediaState::Pdf survives a save/load round-trip.
        let fit_pdf = MediaState::Pdf {
            zoom: fit_page,
            page: 3,
            layout: Default::default(),
            dark_appearance: false,
            logical_pages: true,
            bookmarks: Vec::new(),
        };
        let restored: MediaState =
            serde_json::from_str(&serde_json::to_string(&fit_pdf).unwrap()).unwrap();
        assert_eq!(restored, fit_pdf);
    }

    #[test]
    fn audio_extensions_and_container_signatures() {
        for (file, head, label) in [
            ("clip.AiF", &b"FORM\0\0\x10\0AIFF"[..], "AIFF"),
            ("clip.caf", &b"caff\0\x01\0\0"[..], "CAF"),
        ] {
            assert_eq!(audio_format_from_extension(Path::new(file)), Some(label));
            assert_eq!(
                detect_kind_from_bytes(Path::new("wrong.png"), Some(head)),
                Some(ViewerKind::Audio)
            );
            assert_eq!(
                detect_audio_format_from_bytes(Path::new("wrong.png"), Some(head)),
                Some(label)
            );
        }
    }

    #[test]
    fn detects_all_v1_audio_formats() {
        // Hand-built format heads: magic sits at offset 0 for every v1 audio type.
        const WAV_HEAD: &[u8] = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        const MP3_ID3_HEAD: &[u8] = b"ID3\x04\x00\x00\x00\x00\x00\x00";
        const MP3_FRAME_HEAD: &[u8] = b"\xFF\xFB\x90\x00";
        const FLAC_HEAD: &[u8] = b"fLaC\x00\x00\x00\x22";
        const OGG_HEAD: &[u8] = b"OggS\x00\x02\x00\x00";
        // Ogg page whose first packet header is `OpusHead` at offset 28.
        const OGG_OPUS_HEAD: &[u8] = b"OggS\x00\x02\x00\x00\x00\x00\x00\x00\x00\x00\x01\x02\x03\x04\x00\x00\x00\x01\x00\x00\x00\x00\x01\x1eOpusHead";
        const M4A_HEAD: &[u8] = b"\x00\x00\x00\x20ftypM4A\x00\x00\x00\x00M4A mp42";
        const AAC_ADTS_HEAD: &[u8] = b"\xFF\xF1\x50\x80\x00\x1F";

        let cases: &[(&str, &[u8], &str)] = &[
            ("tone.wav", WAV_HEAD, "WAV"),
            ("song.mp3", MP3_ID3_HEAD, "MP3"),
            ("song.mp3", MP3_FRAME_HEAD, "MP3"),
            ("album.flac", FLAC_HEAD, "FLAC"),
            ("audio.ogg", OGG_HEAD, "OGG"),
            ("voice.ogg", OGG_OPUS_HEAD, "OPUS"),
            ("voice.opus", OGG_OPUS_HEAD, "OPUS"),
            ("track.m4a", M4A_HEAD, "M4A"),
            ("stream.aac", AAC_ADTS_HEAD, "AAC"),
        ];
        for (name, bytes, expected_fmt) in cases {
            let path = Path::new(name);
            assert_eq!(
                detect_audio_format_from_bytes(path, Some(bytes)),
                Some(*expected_fmt),
                "failed for {name}"
            );
            assert_eq!(
                detect_kind_from_bytes(path, Some(bytes)),
                Some(ViewerKind::Audio),
                "kind failed for {name}"
            );
        }

        // Extension-only labels (bytes unavailable — e.g. restored missing files).
        assert_eq!(
            audio_format_from_extension(Path::new("restored.OGA")),
            Some("OGG")
        );
        assert_eq!(
            audio_format_from_extension(Path::new("restored.wav")),
            Some("WAV")
        );
        assert_eq!(audio_format_from_extension(Path::new("notes.md")), None);

        // Audio magic wins over misnamed extensions.
        assert_eq!(
            detect_audio_format_from_bytes(Path::new("song.dat"), Some(MP3_ID3_HEAD)),
            Some("MP3")
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("tone.txt"), Some(WAV_HEAD)),
            Some(ViewerKind::Audio)
        );

        // Generic MPEG-4 video (ftypisom) stays unclassified, even named .m4a.
        const MP4_VIDEO_HEAD: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isomiso2";
        assert_eq!(
            detect_kind_from_bytes(Path::new("clip.m4a"), Some(MP4_VIDEO_HEAD)),
            None
        );

        // Corrupt bytes with an audio extension still classify as Audio so the
        // viewer renders its error card; unknown binary without an audio
        // extension stays None.
        assert_eq!(
            detect_kind_from_bytes(Path::new("broken.mp3"), Some(b"not-audio")),
            Some(ViewerKind::Audio)
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("blob.bin"), Some(&[0x00, 0x01, 0x02, 0xff])),
            None
        );
    }

    #[test]
    fn audio_state_speed_position_and_time_helpers() {
        // MediaState::Audio serde defaults & validation.
        let default_audio = MediaState::for_kind(ViewerKind::Audio);
        assert_eq!(default_audio.kind(), ViewerKind::Audio);
        assert!(default_audio.is_valid());
        assert_eq!(
            default_audio,
            MediaState::Audio {
                position_ms: 0,
                speed: 1.0,
            }
        );

        let minimal: MediaState = serde_json::from_str(r#"{"kind":"audio"}"#).unwrap();
        assert_eq!(minimal, default_audio);

        // Roundtrip with populated fields.
        let populated = MediaState::Audio {
            position_ms: 92_000,
            speed: 1.25,
        };
        let roundtrip: MediaState =
            serde_json::from_str(&serde_json::to_string(&populated).unwrap()).unwrap();
        assert_eq!(roundtrip, populated);

        // Stale speeds from old sessions stay structurally valid; viewers clamp
        // on load, but an out-of-range or non-finite speed is rejected outright.
        assert!(
            !MediaState::Audio {
                position_ms: 0,
                speed: 4.0,
            }
            .is_valid()
        );
        assert!(
            !MediaState::Audio {
                position_ms: 0,
                speed: f32::NAN,
            }
            .is_valid()
        );
        assert!(
            MediaState::Audio {
                position_ms: u64::MAX,
                speed: 2.0,
            }
            .is_valid()
        );

        // Speed cycling walks AUDIO_SPEEDS in order and wraps 2× → 0.5×.
        assert_eq!(next_audio_speed(0.5), 0.75);
        assert_eq!(next_audio_speed(1.0), 1.25);
        assert_eq!(next_audio_speed(2.0), 0.5);
        // Invalid current speeds normalize to 1× before stepping.
        assert_eq!(next_audio_speed(f32::NAN), 1.25);
        assert_eq!(next_audio_speed(9.0), 1.25);
        assert_eq!(clamp_audio_speed(0.4), 1.0);
        assert_eq!(clamp_audio_speed(1.5), 1.5);

        // Time labels and position clamping.
        assert_eq!(format_audio_time(0), "0:00");
        assert_eq!(format_audio_time(4_200), "0:04");
        assert_eq!(format_audio_time(65_000), "1:05");
        assert_eq!(format_audio_time(3_723_000), "1:02:03");
        assert_eq!(clamp_audio_position(150_000, 120_000), 120_000);
        assert_eq!(clamp_audio_position(150_000, 0), 0);
    }

    /// One stored (uncompressed) zip local file header. `infer`'s OOXML rule
    /// only scans local headers and requires the entry layout of a real
    /// document: first entry `[Content_Types].xml`, then a relationship part,
    /// then two consecutive entries under `word/` (its 3rd- and 4th-entry
    /// subdirectory probe).
    fn zip_local_entry(name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&0u32.to_le_bytes()); // crc32
        out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // compressed size
        out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // uncompressed size
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra length
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        out
    }

    fn docx_head() -> Vec<u8> {
        let mut head = zip_local_entry(b"[Content_Types].xml", b"<Types/>");
        head.extend_from_slice(&zip_local_entry(b"_rels/.rels", b"<Relationships/>"));
        head.extend_from_slice(&zip_local_entry(b"word/document.xml", b"<w:document/>"));
        head.extend_from_slice(&zip_local_entry(
            b"word/_rels/document.xml.rels",
            b"<Relationships/>",
        ));
        head
    }

    fn odt_head() -> Vec<u8> {
        let mut head = zip_local_entry(b"mimetype", crate::odt::ODT_MIMETYPE.as_bytes());
        head.extend_from_slice(&zip_local_entry(
            b"content.xml",
            b"<office:document-content/>",
        ));
        head
    }

    #[test]
    fn detects_odt_kind_from_extension_and_zip_mimetype() {
        // The hand-built header must match infer's real odt classification,
        // which reads the stored zip `mimetype` member at a fixed offset.
        assert_eq!(
            infer::get(&odt_head()).map(|ty| ty.mime_type()),
            Some(crate::odt::ODT_MIMETYPE)
        );

        let head = odt_head();
        // ODT content wins over misnamed extensions: the zip mimetype member
        // routes any extension to the doc viewer.
        assert_eq!(
            detect_kind_from_bytes(Path::new("notes.bin"), Some(&head)),
            Some(ViewerKind::Doc)
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("notes.zip"), Some(&head)),
            Some(ViewerKind::Doc)
        );

        // Corrupt bytes with an .odt extension still classify as Doc so the
        // viewer renders its error card.
        assert_eq!(
            detect_kind_from_bytes(Path::new("broken.odt"), Some(b"not-an-odt")),
            Some(ViewerKind::Doc)
        );

        // A generic zip (no leading stored mimetype member for infer's fixed
        // offset) keeps the .odt extension eligible for the doc viewer, whose
        // error card handles archives that are not documents after all.
        let plain_zip = zip_local_entry(b"content.xml", &[b'<'; 4096]);
        assert_eq!(
            infer::get(&plain_zip).map(|ty| ty.mime_type()),
            Some("application/zip")
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("big.odt"), Some(&plain_zip)),
            Some(ViewerKind::Doc)
        );

        // Extension fallback keeps restored tabs' kinds when bytes are missing.
        assert_eq!(
            detect_kind_from_bytes(Path::new("/nonexistent/restored.odt"), None),
            Some(ViewerKind::Doc)
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("/nonexistent/restored.ODT"), None),
            Some(ViewerKind::Doc)
        );

        // Format labels: ODT alongside DOCX, case-insensitive.
        assert_eq!(doc_format_from_extension(Path::new("a.odt")), Some("ODT"));
        assert_eq!(doc_format_from_extension(Path::new("a.ODT")), Some("ODT"));
        assert_eq!(doc_format_from_extension(Path::new("a.docx")), Some("DOCX"));
        assert_eq!(doc_format_from_extension(Path::new("a.RTF")), Some("RTF"));
        let rtf = Some(&br"{\rtf1 text}"[..]);
        assert_eq!(
            detect_kind_from_bytes(Path::new("a.rtf"), rtf),
            Some(ViewerKind::Doc)
        );
        assert_ne!(
            detect_kind_from_bytes(Path::new("a.txt"), rtf),
            Some(ViewerKind::Doc)
        );
        assert_eq!(doc_format_from_extension(Path::new("a.doc")), None);
    }

    #[test]
    fn model3d_routes_before_archives_but_zip_members_do_not_change_the_route() {
        use std::io::{Cursor, Write};
        let dir = std::env::temp_dir().join(format!("omni-model-route-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in [
            "usd", "USDZ", "usda", "usdc", "gltf", "glb", "stl", "obj", "ply", "abc", "mtlx", "vdb",
        ] {
            let path = dir.join(format!("asset.{ext}"));
            std::fs::write(&path, b"damaged").unwrap();
            assert_eq!(
                file_route(&path),
                FileRoute::Viewer(ViewerKind::Model3d),
                "{ext}"
            );
        }
        for (name, member, route) in [
            (
                "model.usdz",
                "scene.usda",
                FileRoute::Viewer(ViewerKind::Model3d),
            ),
            ("bundle.zip", "mesh.gltf", FileRoute::Paged),
        ] {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            zip.start_file(member, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"{}").unwrap();
            let path = dir.join(name);
            std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
            assert_eq!(file_route(&path), route);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn office_packages_open_whatever_order_their_members_are_in() {
        use std::io::{Cursor, Write};
        let dir = tempfile::tempdir().unwrap();
        // Incompressible, so the telling members lie far past the sniffed head.
        let mut seed = 1u32;
        let filler: Vec<u8> = (0..20_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        let write = |name: &str, members: &[(&str, &[u8])]| {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for (member, data) in members {
                zip.start_file(*member, zip::write::SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(data).unwrap();
            }
            let path = dir.path().join(name);
            std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
            path
        };
        let types: (&str, &[u8]) = ("[Content_Types].xml", b"<Types/>");
        for (name, part, kind) in [
            ("openpyxl.xlsx", "xl/workbook.xml", ViewerKind::Sheet),
            ("late.docx", "word/document.xml", ViewerKind::Doc),
            ("late.pptx", "ppt/presentation.xml", ViewerKind::Slides),
            // Content wins over a wrong Office extension.
            ("sheet.docx", "xl/workbook.xml", ViewerKind::Sheet),
        ] {
            let path = write(
                name,
                &[("docProps/app.xml", &filler), (part, b"<x/>"), types],
            );
            assert_eq!(detect_kind(&path), Some(kind), "{name}");
            assert_eq!(file_route(&path), FileRoute::Viewer(kind), "{name}");
        }
        for (name, mime, kind) in [
            (
                "late.ods",
                "application/vnd.oasis.opendocument.spreadsheet",
                ViewerKind::Sheet,
            ),
            ("late.odt", crate::odt::ODT_MIMETYPE, ViewerKind::Doc),
            (
                "late.odp",
                "application/vnd.oasis.opendocument.presentation",
                ViewerKind::Slides,
            ),
        ] {
            let path = write(
                name,
                &[("content.xml", &filler), ("mimetype", mime.as_bytes())],
            );
            assert_eq!(file_route(&path), FileRoute::Viewer(kind), "{name}");
        }
        // A plain archive under a spreadsheet name still lists its files.
        let plain = write("plain.xlsx", &[("notes.txt", b"hello")]);
        assert_eq!(file_route(&plain), FileRoute::Paged);
    }

    #[test]
    fn detects_docx_kind_and_rejects_legacy_doc() {
        // The hand-built header must match infer's real docx classification.
        assert_eq!(
            infer::get(&docx_head()).map(|ty| ty.mime_type()),
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
        );

        let head = docx_head();
        // Docx magic wins over misnamed extensions.
        assert_eq!(
            detect_kind_from_bytes(Path::new("report.docx"), Some(&head)),
            Some(ViewerKind::Doc)
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("report.dat"), Some(&head)),
            Some(ViewerKind::Doc)
        );

        // Corrupt bytes with a docx extension still classify as Doc so the
        // viewer renders its error card.
        assert_eq!(
            detect_kind_from_bytes(Path::new("broken.docx"), Some(b"not-a-docx")),
            Some(ViewerKind::Doc)
        );

        // Real docx archives whose large early parts push the 4th zip local
        // header past infer's OOXML scan window report as a generic zip; the
        // .docx extension keeps them eligible for the doc viewer (the 3-entry
        // layout below is exactly what infer cannot classify as docx).
        let mut big_docx_like = zip_local_entry(b"[Content_Types].xml", b"<Types/>");
        big_docx_like.extend_from_slice(&zip_local_entry(b"_rels/.rels", b"<Relationships/>"));
        big_docx_like.extend_from_slice(&zip_local_entry(
            b"word/document.xml",
            &[b'<'; 4096], // a large document part, no 4th entry nearby
        ));
        assert_eq!(
            infer::get(&big_docx_like).map(|ty| ty.mime_type()),
            Some("application/zip")
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("big.docx"), Some(&big_docx_like)),
            Some(ViewerKind::Doc)
        );

        // The leniency stays extension-bound: a generic zip with any other
        // extension stays unclassified, and image-zip content still wins.
        assert_eq!(
            detect_kind_from_bytes(
                Path::new("fake.dat"),
                Some(b"PK\x03\x04 placeholder-not-docx")
            ),
            None
        );

        // Extension fallback keeps restored tabs' kinds when bytes are missing;
        // legacy binary .doc stays out of scope in both branches.
        assert_eq!(
            detect_kind_from_bytes(Path::new("/nonexistent/restored.docx"), None),
            Some(ViewerKind::Doc)
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("/nonexistent/restored.DOCX"), None),
            Some(ViewerKind::Doc)
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("/nonexistent/legacy.doc"), None),
            None
        );
        const OLE2_HEAD: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1\x00\x00";
        assert_eq!(
            detect_kind_from_bytes(Path::new("legacy.doc"), Some(OLE2_HEAD)),
            None
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("misnamed.docx"), Some(OLE2_HEAD)),
            None
        );

        // Disk classification end to end.
        let dir = std::env::temp_dir().join(format!("omni-viewer-doc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manual.docx"), &head).unwrap();
        assert_eq!(detect_kind(&dir.join("manual.docx")), Some(ViewerKind::Doc));
        std::fs::write(dir.join("misnamed.doc"), &head).unwrap();
        assert_eq!(
            detect_kind(&dir.join("misnamed.doc")),
            Some(ViewerKind::Doc)
        );
        std::fs::remove_dir_all(dir).unwrap();

        // MediaState::Doc serde defaults & validation.
        let default_doc = MediaState::for_kind(ViewerKind::Doc);
        assert_eq!(default_doc.kind(), ViewerKind::Doc);
        assert!(default_doc.is_valid());
        assert_eq!(
            default_doc,
            MediaState::Doc {
                zoom: ZoomState::default(),
                position: DocPosition::default(),
            }
        );

        let minimal: MediaState = serde_json::from_str(r#"{"kind":"doc"}"#).unwrap();
        assert_eq!(minimal, default_doc);
        // A record from before reading positions keeps its zoom.
        let mut old = serde_json::to_value(&default_doc).unwrap();
        old.as_object_mut().unwrap().remove("position");
        assert_eq!(
            serde_json::from_value::<MediaState>(old).unwrap(),
            default_doc
        );
        let read = MediaState::Doc {
            zoom: ZoomState::default(),
            position: DocPosition {
                block: 12,
                within: 250,
            },
        };
        let stored = serde_json::to_string(&read).unwrap();
        assert_eq!(serde_json::from_str::<MediaState>(&stored).unwrap(), read);

        let roundtrip: MediaState =
            serde_json::from_str(&serde_json::to_string(&default_doc).unwrap()).unwrap();
        assert_eq!(roundtrip, default_doc);
    }

    #[test]
    fn delimited_text_classifies_by_extension_only_as_sheet() {
        let dir = std::env::temp_dir().join(format!("omni-viewer-csv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let csv = dir.join("exports.csv");
        std::fs::write(&csv, b"a,b\n1,2\n").unwrap();
        assert_eq!(detect_kind(&csv), Some(ViewerKind::Sheet));

        let tsv = dir.join("exports.TSV");
        std::fs::write(&tsv, b"a\tb\n1\t2\n").unwrap();
        assert_eq!(detect_kind(&tsv), Some(ViewerKind::Sheet));

        // Extension-only: PNG magic bytes under a .csv name keep the
        // extension's own classification, and text extensions still fall
        // through to the editor.
        let png_as_csv = dir.join("actually-png.csv");
        std::fs::write(&png_as_csv, PNG_HEAD).unwrap();
        assert_eq!(detect_kind(&png_as_csv), Some(ViewerKind::Sheet));
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, b"a,b\n").unwrap();
        assert_eq!(detect_kind(&txt), None);
        assert_eq!(detect_kind_from_bytes(Path::new("x.mdx"), None), None);

        // Labels: the inspector reports CSV/TSV like workbook formats,
        // and xlsx keeps its own label.
        assert_eq!(
            spreadsheet_format_from_extension(Path::new("a.csv")),
            Some("CSV")
        );
        assert_eq!(
            spreadsheet_format_from_extension(Path::new("a.tsv")),
            Some("TSV")
        );
        assert_eq!(
            spreadsheet_format_from_extension(Path::new("a.xlsx")),
            Some("XLSX")
        );
        assert_eq!(spreadsheet_format_from_extension(Path::new("a.txt")), None);

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn markdown_classifies_by_extension_only_with_its_own_state() {
        let dir = std::env::temp_dir().join(format!("omni-viewer-markdown-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let notes = dir.join("notes.md");
        std::fs::write(&notes, "# Head\n\nBody.\n").unwrap();
        assert_eq!(detect_kind(&notes), Some(ViewerKind::Markdown));

        let guide = dir.join("guide.MARKDOWN");
        std::fs::write(&guide, "text\n").unwrap();
        assert_eq!(detect_kind(&guide), Some(ViewerKind::Markdown));

        // Extension-only: even PNG magic bytes never override a .md name,
        // and no markdown bytes reclassify another extension.
        let png_as_md = dir.join("actually-png.md");
        std::fs::write(&png_as_md, PNG_HEAD).unwrap();
        assert_eq!(detect_kind(&png_as_md), Some(ViewerKind::Markdown));
        let md_as_txt = dir.join("notes.txt");
        std::fs::write(&md_as_txt, b"# Head\n\nBody.\n").unwrap();
        assert_eq!(detect_kind(&md_as_txt), None);
        assert_eq!(
            markdown_format_from_extension(Path::new("a.md")),
            Some("Markdown")
        );
        assert_eq!(
            markdown_format_from_extension(Path::new("a.markdown")),
            Some("Markdown")
        );
        assert_eq!(markdown_format_from_extension(Path::new("a.mdown")), None);

        // MediaState::Markdown serde defaults, kind and validation.
        let default_md = MediaState::for_kind(ViewerKind::Markdown);
        assert_eq!(default_md.kind(), ViewerKind::Markdown);
        assert!(default_md.is_valid());
        assert_eq!(default_md, MediaState::Markdown {});

        for name in ["a.html", "a.HTM", "a.xhtml"] {
            assert_eq!(
                detect_kind_from_bytes(Path::new(name), Some(b"%PDF-1.7")),
                Some(ViewerKind::Html),
                "{name}"
            );
        }
        let html = MediaState::for_kind(ViewerKind::Html);
        assert_eq!(html.kind(), ViewerKind::Html);
        assert!(html.is_valid());
        let minimal: MediaState = serde_json::from_str(r#"{"kind":"markdown"}"#).unwrap();
        assert_eq!(minimal, default_md);
        let roundtrip: MediaState =
            serde_json::from_str(&serde_json::to_string(&default_md).unwrap()).unwrap();
        assert_eq!(roundtrip, default_md);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn json_is_command_only_and_never_classifies_from_files() {
        // No extension or magic-byte path ever yields ViewerKind::Json: .json
        // files open the editor; the tree tab exists only via the palette.
        for name in ["data.json", "data.JSON", "/nonexistent/data.json"] {
            assert_eq!(detect_kind(Path::new(name)), None, "{name}");
        }
        assert_eq!(
            detect_kind_from_bytes(Path::new("x.json"), Some(b"{\"a\":1}")),
            None
        );
        assert_eq!(detect_kind_from_bytes(Path::new("x.json"), None), None);

        // MediaState::Json serde defaults, kind and validation match Doc {}.
        let default_json = MediaState::for_kind(ViewerKind::Json);
        assert_eq!(default_json.kind(), ViewerKind::Json);
        assert!(default_json.is_valid());
        assert_eq!(default_json, MediaState::Json {});
        let minimal: MediaState = serde_json::from_str(r#"{"kind":"json"}"#).unwrap();
        assert_eq!(minimal, default_json);
        let roundtrip: MediaState =
            serde_json::from_str(&serde_json::to_string(&default_json).unwrap()).unwrap();
        assert_eq!(roundtrip, default_json);
    }

    #[test]
    fn zoom_clamp_step_fit_and_cursor_math() {
        let mut z = ZoomState::default();
        assert!(z.is_fit());
        // Small 200x100 image inside 800x600 pane: fit never upscales past 1.0.
        assert_eq!(z.effective_scale(200.0, 100.0, 800.0, 600.0), 1.0);
        // Large 1600x1200 image inside 800x600 pane: shrinks to 0.5.
        assert_eq!(z.effective_scale(1600.0, 1200.0, 800.0, 600.0), 0.5);

        // Step zoom in/out and clamp boundaries (0.1..=8.0).
        z.zoom_in(0.5);
        assert!(!z.is_fit());
        assert!((z.scale.unwrap() - 0.625).abs() < 1e-9);
        z.zoom_out(z.scale.unwrap());
        assert!((z.scale.unwrap() - 0.5).abs() < 1e-9);

        z.set_scale(100.0);
        assert_eq!(z.scale, Some(MAX_ZOOM));
        z.zoom_in(MAX_ZOOM);
        assert_eq!(z.scale, Some(MAX_ZOOM));

        z.set_scale(0.001);
        assert_eq!(z.scale, Some(MIN_ZOOM));
        z.zoom_out(MIN_ZOOM);
        assert_eq!(z.scale, Some(MIN_ZOOM));

        z.set_scale(f64::NAN);
        assert_eq!(z.scale, Some(1.0));

        // Zoom around an off-center cursor keeps the target pixel stationary under the cursor.
        z.set_actual_size();
        let (iw, ih, vw, vh) = (1000.0, 800.0, 800.0, 600.0);
        let (cursor_x, cursor_y) = (500.0, 250.0);
        let (x0, y0, _, _) = z.displayed_rect(iw, ih, vw, vh);
        let img_px_x = (cursor_x - x0) / 1.0;
        let img_px_y = (cursor_y - y0) / 1.0;
        z.zoom_around(2.0, cursor_x, cursor_y, iw, ih, vw, vh);
        assert_eq!(z.scale, Some(2.0));
        let (x1, y1, _, _) = z.displayed_rect(iw, ih, vw, vh);
        assert!(((x1 + img_px_x * 2.0) - cursor_x).abs() < 1e-6);
        assert!(((y1 + img_px_y * 2.0) - cursor_y).abs() < 1e-6);

        // Reset fit clears scale and pan.
        z.reset_fit();
        assert_eq!(z, ZoomState::default());
    }

    #[test]
    fn clamp_pan_stops_exactly_at_image_edges() {
        // Fit mode: small image inside larger pane cannot pan at all.
        let mut fit = ZoomState::default();
        fit.pan_by(50.0, -40.0, 200.0, 100.0, 800.0, 600.0);
        assert_eq!((fit.pan_x, fit.pan_y), (0.0, 0.0));

        // Fit mode: oversized image shrunk to fit cannot pan at all.
        let mut shrunk = ZoomState::default();
        shrunk.pan_by(200.0, 200.0, 1600.0, 1200.0, 800.0, 600.0);
        assert_eq!((shrunk.pan_x, shrunk.pan_y), (0.0, 0.0));

        // Overflow on both axes: displayed_rect stops flush with viewport edges.
        let (iw, ih, vw, vh) = (1200.0, 1000.0, 800.0, 600.0);
        let mut overflow = ZoomState::default();
        overflow.set_actual_size();
        // Push past top-left (positive pan moves image right/down).
        overflow.pan_by(999.0, 999.0, iw, ih, vw, vh);
        assert_eq!((overflow.pan_x, overflow.pan_y), (200.0, 200.0));
        let (x, y, w, h) = overflow.displayed_rect(iw, ih, vw, vh);
        assert!((x - 0.0).abs() < 1e-9);
        assert!((y - 0.0).abs() < 1e-9);
        assert!((w - iw).abs() < 1e-9);
        assert!((h - ih).abs() < 1e-9);

        // Push past bottom-right with scroll-sized deltas.
        let mut scroll_path = ZoomState::default();
        scroll_path.set_actual_size();
        for _ in 0..100 {
            scroll_path.pan_by(-10.0, -10.0, iw, ih, vw, vh);
        }
        assert_eq!((scroll_path.pan_x, scroll_path.pan_y), (-200.0, -200.0));
        let (x, y, w, h) = scroll_path.displayed_rect(iw, ih, vw, vh);
        assert!(((x + w) - vw).abs() < 1e-9);
        assert!(((y + h) - vh).abs() < 1e-9);

        // Drag-path parity: a single large delta lands on the same bound.
        let mut drag_path = ZoomState::default();
        drag_path.set_actual_size();
        drag_path.pan_by(-1000.0, -1000.0, iw, ih, vw, vh);
        assert_eq!(
            (drag_path.pan_x, drag_path.pan_y),
            (scroll_path.pan_x, scroll_path.pan_y)
        );

        // Re-clamp after zoom-out until image fits returns pan to zero.
        let mut zoomed = ZoomState::default();
        zoomed.set_scale(2.0);
        zoomed.pan_by(500.0, 500.0, 400.0, 300.0, 800.0, 600.0);
        assert_eq!((zoomed.pan_x, zoomed.pan_y), (0.0, 0.0));
        zoomed.set_scale(3.0);
        zoomed.pan_by(500.0, 500.0, 400.0, 300.0, 800.0, 600.0);
        assert_eq!((zoomed.pan_x, zoomed.pan_y), (200.0, 150.0));
        zoomed.set_scale(1.0);
        zoomed.clamp_pan(400.0, 300.0, 800.0, 600.0);
        assert_eq!((zoomed.pan_x, zoomed.pan_y), (0.0, 0.0));

        // Cursor-anchored zoom keeps image edges covering the viewport when overflowing.
        let mut cursor_z = ZoomState::default();
        cursor_z.set_actual_size();
        cursor_z.zoom_around(2.0, 780.0, 580.0, iw, ih, vw, vh);
        let (cx, cy, cw, ch) = cursor_z.displayed_rect(iw, ih, vw, vh);
        assert!(cx <= 1e-9 && cx + cw >= vw - 1e-9);
        assert!(cy <= 1e-9 && cy + ch >= vh - 1e-9);
    }

    #[test]
    fn restore_and_resize_reclamp_pan_against_new_viewport() {
        // A pan offset valid under a larger viewport (1200x900) for a 2000x1500 image at 1x
        // has max_x = 400, max_y = 300. When restored into an 800x600 viewport, max_x = 600, max_y = 450
        // (stays valid). When restored into a 1600x1200 viewport, max_x = 200, max_y = 150 (clamps).
        let (iw, ih) = (2000.0, 1500.0);
        let mut restored = ZoomState {
            scale: Some(1.0),
            fit_page: false,
            pan_x: 400.0,
            pan_y: -300.0,
        };
        restored.clamp_pan(iw, ih, 800.0, 600.0);
        assert_eq!((restored.pan_x, restored.pan_y), (400.0, -300.0));

        // Restoring into a viewport wider/taller than the previous one shrinks overflow.
        restored.clamp_pan(iw, ih, 1600.0, 1200.0);
        assert_eq!((restored.pan_x, restored.pan_y), (200.0, -150.0));

        // Restoring into a viewport larger than the image zeroes pan completely.
        restored.clamp_pan(iw, ih, 2400.0, 1800.0);
        assert_eq!((restored.pan_x, restored.pan_y), (0.0, 0.0));

        // Zero-sized viewport (pre-layout default) leaves the restored offset untouched.
        let mut pending = ZoomState {
            scale: Some(1.0),
            fit_page: false,
            pan_x: 250.0,
            pan_y: -150.0,
        };
        pending.clamp_pan(iw, ih, 0.0, 0.0);
        assert_eq!((pending.pan_x, pending.pan_y), (250.0, -150.0));
    }

    #[test]
    fn zoom_by_factor_starts_from_visible_fit_clamps_and_ignores_invalid() {
        // Starts from visible shrink-to-fit scale (0.5 for 1600x1200 in 800x600).
        let (iw, ih, vw, vh) = (1600.0, 1200.0, 800.0, 600.0);
        let mut z = ZoomState::default();
        let fit = z.effective_scale(iw, ih, vw, vh);
        assert_eq!(fit, 0.5);
        z.zoom_by_factor(fit, 1.2);
        assert!((z.scale.unwrap() - 0.6).abs() < 1e-9);

        // Cumulative factors compose multiplicatively.
        z.zoom_by_factor(z.scale.unwrap(), 1.5);
        assert!((z.scale.unwrap() - 0.9).abs() < 1e-9);

        // Clamps at MAX_ZOOM and MIN_ZOOM.
        z.zoom_by_factor(z.scale.unwrap(), 100.0);
        assert_eq!(z.scale, Some(MAX_ZOOM));
        z.zoom_by_factor(z.scale.unwrap(), 0.001);
        assert_eq!(z.scale, Some(MIN_ZOOM));

        // Non-finite, non-positive, and negligible factors are no-ops.
        let snapshot = z;
        for bad in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            -2.0,
            1.0,
            1.00001,
        ] {
            z.zoom_by_factor(z.scale.unwrap(), bad);
            assert_eq!(z, snapshot, "factor {bad} must be a no-op");
        }

        // Center-anchored zoom followed by clamp_pan keeps pan legal.
        let mut panned = ZoomState {
            scale: Some(2.0),
            fit_page: false,
            pan_x: 1200.0,
            pan_y: 900.0,
        };
        panned.zoom_by_factor(2.0, 0.5);
        panned.clamp_pan(iw, ih, vw, vh);
        assert_eq!((panned.pan_x, panned.pan_y), (400.0, 300.0));
    }

    #[test]
    fn zoom_factor_from_scroll_handles_lines_pixels_and_negligible_deltas() {
        assert_eq!(zoom_factor_from_scroll(true, 0.0), None);
        assert_eq!(zoom_factor_from_scroll(true, 1e-5), None);
        assert_eq!(zoom_factor_from_scroll(false, 0.0), None);
        assert_eq!(zoom_factor_from_scroll(false, 0.01), None);
        assert_eq!(zoom_factor_from_scroll(true, f64::NAN), None);
        assert_eq!(zoom_factor_from_scroll(false, f64::INFINITY), None);

        let line_up = zoom_factor_from_scroll(true, 1.0).expect("line up");
        assert!((line_up - 1.15).abs() < 1e-9);
        let line_down = zoom_factor_from_scroll(true, -1.0).expect("line down");
        assert!(line_down < 1.0);

        let px_up = zoom_factor_from_scroll(false, 10.0).expect("px up");
        assert!((px_up - (0.1_f64).exp()).abs() < 1e-9);
        let px_down = zoom_factor_from_scroll(false, -10.0).expect("px down");
        assert!(px_down < 1.0);
    }

    // #262 directory-tab content sniffing.
    /// Hand-built minimal CFB (OLE2) container whose root entry carries the
    /// Excel workbook CLSID — the smallest byte sequence infer classifies as
    /// `application/vnd.ms-excel`.
    fn minimal_ole2_xls_head() -> Vec<u8> {
        let mut v = vec![0u8; 512];
        v[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        v[24..26].copy_from_slice(&0x003Eu16.to_le_bytes()); // minor version
        v[26..28].copy_from_slice(&0x0003u16.to_le_bytes()); // v3, 512-byte sectors
        v[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes()); // little-endian
        v[30..32].copy_from_slice(&9u16.to_le_bytes()); // sector shift
        v[32..34].copy_from_slice(&6u16.to_le_bytes()); // mini sector shift
        v[44..48].copy_from_slice(&1u32.to_le_bytes()); // one FAT sector
        v[48..52].copy_from_slice(&1u32.to_le_bytes()); // directory at sector 1
        v[56..60].copy_from_slice(&4096u32.to_le_bytes()); // mini stream cutoff
        v[60..64].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes()); // no mini FAT
        v[64..68].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes()); // no DIFAT chain
        v[68..72].copy_from_slice(&0xFFFFFFFEu32.to_le_bytes()); // DIFAT chain ends here
        v[72..76].copy_from_slice(&0u32.to_le_bytes()); // zero DIFAT sectors
        // DIFAT: FAT sector at 0, remaining entries FREE_SECT.
        v[76..80].copy_from_slice(&0u32.to_le_bytes());
        for cell in v[80..512].chunks_mut(4) {
            cell.copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        }
        // FAT sector: FAT[0]=FATSECT, FAT[1]=ENDOFCHAIN (directory), rest free.
        let mut fat = vec![0u8; 512];
        for (i, cell) in [0xFFFFFFFDu32, 0xFFFFFFFE].iter().enumerate() {
            fat[i * 4..i * 4 + 4].copy_from_slice(&cell.to_le_bytes());
        }
        for cell in fat[8..].chunks_mut(4) {
            cell.copy_from_slice(&0xFFFFFFFFu32.to_le_bytes());
        }
        v.extend_from_slice(&fat);
        // Directory sector: Root Entry with the Excel CLSID, then empty slots.
        let mut dir = vec![0u8; 512];
        let name: Vec<u8> = "Root Entry"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        dir[0..name.len()].copy_from_slice(&name);
        dir[64..66].copy_from_slice(&(name.len() as u16 + 2).to_le_bytes());
        dir[66] = 5; // root storage entry
        dir[67] = 1; // black
        for cell in dir[68..80].chunks_mut(4) {
            cell.copy_from_slice(&0xFFFFFFFFu32.to_le_bytes()); // no siblings/child
        }
        dir[80..96].copy_from_slice(&[
            0x10, 0x08, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ]);
        v.extend_from_slice(&dir);
        v
    }

    fn padded(head: &[u8]) -> Vec<u8> {
        let mut v = head.to_vec();
        v.resize(300, b'A');
        v
    }

    #[test]
    fn sniff_magic_labels_match_deterministic_precedence() {
        const M4A_HEAD: &[u8] = b"\x00\x00\x00\x20ftypM4A\x00\x00\x00\x00M4A mp42";
        const AAC_ADTS_HEAD: &[u8] = b"\xFF\xF1\x50\x80\x00\x1F";
        let mach = {
            let mut v = vec![0xce, 0xfa, 0xed, 0xfe];
            v.extend_from_slice(b"rest");
            v
        };
        let mut tar = vec![0u8; 257];
        tar.extend_from_slice(b"ustar\x000000\x00");
        let tar_name = &tar[..];
        let zip = padded(b"PK\x03\x04rest");
        let zip_name = &zip[..];
        let opus = {
            let mut v = padded(b"OggS\x00\x02\x00\x00rest");
            v[28..36].copy_from_slice(b"OpusHead");
            v
        };
        let mp3 = padded(b"ID3\x04\x00\x00\x00\x00\x00\x00");
        let wav = padded(b"RIFF\x24\x00\x00\x00WAVEfmt ");
        let flac = padded(b"fLaC\x00\x00\x00\x22");
        let mut webm = b"\x1aE\xdf\xa3\x42\x82\x84webm".to_vec();
        webm.resize(300, b'A');
        let ogg = padded(b"OggS\x00\x02\x00\x00rest");
        let elf = padded(b"\x7fELF\x02\x01\x01\x00rest");
        let xlsx = xlsx_head();
        let docx = docx_head();
        let ole2_xls = minimal_ole2_xls_head();
        // AIFF matches `audio/x-aiff`, which no specific label covers, so it
        // exercises the generic `audio/*` fallback label.
        let aiff = padded(b"FORM\x00\x00\x10\x00AIFF");
        let cases: &[(&[u8], &str)] = &[
            (b"%PDF-1.7\n1 0 obj\n", "PDF"),
            (PNG_HEAD, "PNG"),
            (JPEG_HEAD, "JPEG"),
            (GIF_HEAD, "GIF"),
            (WEBP_HEAD, "WebP"),
            (BMP_HEAD, "BMP"),
            (TIFF_LE_HEAD, "TIFF"),
            (HEIC_HEAD, "HEIC"),
            (AVIF_HEAD, "AVIF"),
            (
                b"\x00\x00\x01\x00\x01\x00\x10\x10\x00\x00\x01\x00\x20\x00",
                "ICO",
            ),
            (&xlsx, "XLSX"),
            (&docx, "DOCX"),
            (&odt_head(), "ODT"),
            (b"\x1f\x8b\x08\x00rest", "GZIP"),
            (b"Rar!\x1a\x07\x01\x00rest", "RAR"),
            (b"7z\xbc\xaf\x27\x1crest", "7Z"),
            (tar_name, "TAR"),
            (zip_name, "ZIP"),
            (&elf, "Executable"),
            (&mach, "Executable"),
            (b"\x00asm\x01\x00\x00\x00", "WASM"),
            (&ogg, "OGG"),
            (&opus, "OPUS"),
            (&mp3, "MP3"),
            (&wav, "WAV"),
            (&flac, "FLAC"),
            (M4A_HEAD, "M4A"),
            (AAC_ADTS_HEAD, "AAC"),
            (&ole2_xls, "XLS"),
            (&aiff, "Audio"),
            (&webm, "Video"),
        ];
        for (bytes, expected) in cases {
            assert_eq!(sniff_kind_label_from_bytes(bytes), *expected);
        }
    }

    #[test]
    fn sniff_text_heuristic_script_and_binary_fallback() {
        assert_eq!(
            sniff_kind_label_from_bytes(b"#!/bin/sh\necho hi\n"),
            "Script"
        );
        assert_eq!(sniff_kind_label_from_bytes(b"plain text\n"), "Text");
        assert_eq!(sniff_kind_label_from_bytes(b""), "File");
        // NUL marks binary.
        assert_eq!(sniff_kind_label_from_bytes(b"hello\x00world"), "File");
        // Excessive control bytes mark binary.
        assert_eq!(
            sniff_kind_label_from_bytes(&[1u8, 2, 3, 4].repeat(20)),
            "File"
        );
        // A few stray control bytes stay text.
        assert_eq!(sniff_kind_label_from_bytes(b"a\x0bb\x0cc\n"), "Text");
        // Invalid UTF-8 (not just an incomplete tail) is binary.
        assert_eq!(sniff_kind_label_from_bytes(&[0xc3, 0x28, b'a']), "File");
        // Incomplete trailing multi-byte sequence truncated at the cap is text.
        assert_eq!(sniff_kind_label_from_bytes(&[b'a', 0xc3]), "Text");
        assert_eq!(sniff_kind_label_from_bytes(&[0xe2, 0x82]), "Text");
    }

    /// #431: design, icon, GPU texture, and legacy raster magic gets accurate
    /// Kind labels for extensionless files in directory tabs and the Inspector.
    #[test]
    fn sniff_labels_cover_design_gpu_and_legacy_image_magic() {
        let cases: &[(&[u8], &str)] = &[
            (b"8BPS\x00\x01\x00\x00\x00\x00\x00\x00", "PSD"),
            (b"icns\x00\x00\x10\x00", "ICNS"),
            (
                b"\x00\x00\x01\x00\x01\x00\x10\x10\x00\x00\x01\x00\x20\x00",
                "ICO",
            ),
            (
                &[
                    0xAB, b'K', b'T', b'X', b' ', b'1', b'1', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
                ],
                "KTX",
            ),
            (
                &[
                    0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
                ],
                "KTX2",
            ),
            (
                &{
                    let mut dds = b"DDS ".to_vec();
                    dds.resize(128, 0);
                    dds
                },
                "DDS",
            ),
            (&[0x13, 0xAB, 0xA1, 0x5C, 0x00], "ASTC"),
            (b"PVR\x03\x00\x00\x00\x00", "PVR"),
            (&[0x01, 0xDA, 0x00, 0x01, 0x00, 0x00], "SGI"),
            (b"P1\n4 2\n", "PBM"),
            (b"P4\n4 2\n", "PBM"),
            (b"P2\n4 2\n255\n", "PGM"),
            (b"P5\n4 2\n255\n", "PGM"),
            (b"P3\n4 2\n255\n", "PPM"),
            (b"P6\n4 2\n255\n", "PPM"),
            (b"PF\n4 2\n", "PFM"),
            (b"Pf\n4 2\n", "PFM"),
            (
                &{
                    let mut pntg = vec![0u8; 78];
                    pntg[74..78].copy_from_slice(b"PNTG");
                    pntg
                },
                "PNTG",
            ),
            (
                &{
                    let mut pict = vec![0u8; 526];
                    pict[512..516].copy_from_slice(&[0x00, 0x11, 0x02, 0xFF]);
                    pict
                },
                "PICT",
            ),
            (
                b"#define blob_width 8\n#define blob_height 8\nstatic char bits[] = {0};\n",
                "XBM",
            ),
        ];
        for (bytes, expected) in cases {
            assert_eq!(
                sniff_kind_label_from_bytes(bytes),
                *expected,
                "bytes {bytes:?}"
            );
        }
    }

    /// Plain text must not hijack into the Image viewer (#422 review): a C
    /// header whose `#define MAX_width 80` merely contains `_width` is not an
    /// XBM, and prose after a Netpbm magic (`P1 incident: db down`) is not a
    /// PBM. Real XBM and ASCII/binary Netpbm headers keep their labels.
    #[test]
    fn text_preambles_do_not_sniff_as_xbm_or_netpbm() {
        // A C header is not an XBM: a stray `_width` mention (no define
        // line, no matching `_height`) keeps it text (#422 review probe).
        let c_header = b"/* config */ #define MAX_width 80\nint main(void) { return 0; }\n";
        assert_eq!(sniff_kind_label_from_bytes(c_header), "Text");
        // A genuine width+height define pair with identifier names does
        // sniff XBM (the rule the reviewer set); the error card, not the
        // editor, then reports the missing bitmap.
        assert_eq!(
            sniff_kind_label_from_bytes(
                b"#define MAX_width 80\n#define MAX_height 40\nint main(void) { return 0; }\n"
            ),
            "XBM"
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("config.h"), Some(c_header)),
            None,
            "a C header must not route to the Image viewer"
        );
        // Not an XBM: only a _width define, no matching _height.
        assert_eq!(
            sniff_kind_label_from_bytes(b"#define tile_width 16\nint x;\n"),
            "Text"
        );
        // Not an XBM: a non-identifier name (`2fast_width`) or a non-numeric
        // value.
        assert_eq!(
            sniff_kind_label_from_bytes(
                b"#define 2fast_width 8\n#define 2fast_height 8\nchar b[] = {};"
            ),
            "Text"
        );
        assert_eq!(
            sniff_kind_label_from_bytes(b"#define wide_width auto\n#define wide_height 8\n"),
            "Text"
        );
        // Real XBM keeps its label, with identifier shapes like `cursor1`
        // and extra whitespace.
        assert_eq!(
            sniff_kind_label_from_bytes(
                b"#define cursor1_width 8\n#define  cursor1_height 8\nstatic char cursor1_bits[] = {0x00};"
            ),
            "XBM"
        );
        // Netpbm: the magic must be followed by whitespace and then actual
        // digit content — prose stays out even 4 KiB before digits.
        assert_eq!(sniff_kind_label_from_bytes(b"P1 incident: db down"), "Text");
        assert_eq!(sniff_kind_label_from_bytes(b"P4\ntitle frame\n"), "Text");
        let padded_prose: Vec<u8> = b"P1\n"
            .iter()
            .copied()
            .chain(std::iter::repeat(b' ').take(4000))
            .chain(b"too late 4 2\n".iter().copied())
            .collect();
        assert_eq!(
            sniff_kind_label_from_bytes(&padded_prose),
            "Text",
            "digits beyond the 4 KiB look-ahead must not satisfy Netpbm"
        );
        // Real ASCII and binary Netpbm headers keep their labels, including
        // a `#` comment between magic and dimensions.
        assert_eq!(sniff_kind_label_from_bytes(b"P1\n4 2\n"), "PBM");
        assert_eq!(sniff_kind_label_from_bytes(b"P4\n4 2\n\x00\x00"), "PBM");
        assert_eq!(
            sniff_kind_label_from_bytes(b"P5\n# comment\n8 4\n255\n"),
            "PGM"
        );
        // Route-level: prose files with these preambles never reach the
        // Image viewer.
        assert_eq!(
            detect_kind_from_bytes(
                Path::new("notes.txt"),
                Some(b"P1 incident: db down".as_slice())
            ),
            None
        );
        assert_eq!(
            detect_kind_from_bytes(Path::new("blob"), Some(c_header.as_slice())),
            None
        );
    }

    /// #431 extension fallback: signature-less or damaged files keep their
    /// new-format label so Inspector/Kind stay accurate without content; the
    /// fallback never applies to formats outside the #431 set.
    #[test]
    fn sniff_file_kind_extension_fallback_covers_new_formats_only() {
        let dir = std::env::temp_dir().join(format!("omni-sniff-ext-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        // Signature-less TGA bytes under a .tga name label TGA. The fixture
        // bytes are binary garbage (NUL-marked): recognizable text content
        // keeps sniffing as Text even under a .tga name.
        let tga = dir.join("photo.tga");
        std::fs::write(&tga, b"\x00\x01\x02unrecognizable").unwrap();
        assert_eq!(sniff_file_kind(&tga), "TGA");
        // A damaged PSD keeps its label too.
        let psd = dir.join("art.psd");
        std::fs::write(&psd, b"\x00\x01\x02garbage").unwrap();
        assert_eq!(sniff_file_kind(&psd), "PSD");
        // Unknown extensions still fall back.
        let notes = dir.join("notes.foo");
        std::fs::write(&notes, b"\x00\x01\x02unrecognizable").unwrap();
        assert_eq!(sniff_file_kind(&notes), "File");
        // Classic formats keep their behavior: an unknown-extension text file
        // is Text, not a misclassified image.
        let text = dir.join("blob.bin");
        std::fs::write(&text, b"plain text").unwrap();
        assert_eq!(sniff_file_kind(&text), "Text");
        // And text content under a #431 extension still sniffs as Text.
        let texty_tga = dir.join("notes.tga");
        std::fs::write(&texty_tga, b"plain text").unwrap();
        assert_eq!(sniff_file_kind(&texty_tga), "Text");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sniff_file_kind_wrapper_is_bounded_and_fails_closed() {
        let dir = std::env::temp_dir().join(format!("omni-sniff-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        // Regular file with PNG magic sniffs by content.
        let png = dir.join("extensionless");
        std::fs::write(&png, PNG_HEAD).unwrap();
        assert_eq!(sniff_file_kind(&png), "PNG");

        // Read cap: a script with NULs only after the 4 KiB boundary is text.
        let big = dir.join("truncated_tail");
        let mut body = b"#!/bin/sh\n".to_vec();
        body.resize(SNIFF_READ_CAP as usize, b'a');
        body.extend_from_slice(&[0u8; 64]); // beyond the cap, never read
        std::fs::write(&big, &body).unwrap();
        assert_eq!(sniff_file_kind(&big), "Script");

        // Directory returns the fallback without opening.
        assert_eq!(sniff_file_kind(&dir), "File");
        // Broken symlink returns the fallback.
        let broken = dir.join("broken_link");
        let _ = std::fs::remove_file(&broken);
        std::os::unix::fs::symlink(dir.join("missing-target"), &broken).unwrap();
        assert_eq!(sniff_file_kind(&broken), "File");
        // Missing path returns the fallback.
        assert_eq!(sniff_file_kind(&dir.join("nope")), "File");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn sniff_file_kind_returns_fallback_for_fifo() {
        let dir = std::env::temp_dir().join(format!("omni-sniff-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let fifo = dir.join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        // The `meta.is_file()` gate must reject the FIFO without opening it
        // (opening would block forever waiting for a writer).
        assert_eq!(sniff_file_kind(&fifo), "File");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn video_container_classification_and_routing() {
        const MP4_HEAD: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isomiso2";
        const MOV_HEAD: &[u8] = b"\x00\x00\x00\x14ftypqt  \x00\x00\x02\x00qt  ";
        const M4V_HEAD: &[u8] = b"\x00\x00\x00\x18ftypM4V \x00\x00\x00\x00M4V mp42";
        const M4A_HEAD: &[u8] = b"\x00\x00\x00\x20ftypM4A \x00\x00\x00\x00M4A mp42";
        const WEBM_HEAD: &[u8] = b"\x1a\x45\xdf\xa3\x93\x42\x82\x84webm";
        const MKV_HEAD: &[u8] = b"\x1a\x45\xdf\xa3\x9f\x42\x82\x88matroska";

        assert_eq!(
            detect_video_format_from_bytes(Path::new("clip.mp4"), Some(MP4_HEAD)),
            Some("MP4")
        );
        assert_eq!(
            detect_video_format_from_bytes(Path::new("clip.mov"), Some(MOV_HEAD)),
            Some("MOV")
        );
        assert_eq!(
            detect_video_format_from_bytes(Path::new("clip.m4v"), Some(M4V_HEAD)),
            Some("M4V")
        );
        assert_eq!(
            detect_video_format_from_bytes(Path::new("clip.webm"), Some(WEBM_HEAD)),
            Some("WebM")
        );
        assert_eq!(
            detect_video_format_from_bytes(Path::new("clip.mkv"), Some(MKV_HEAD)),
            Some("MKV")
        );
        // Misnamed binary still classifies by container magic.
        assert_eq!(
            detect_video_format_from_bytes(Path::new("clip.bin"), Some(MP4_HEAD)),
            Some("MP4")
        );
        assert_eq!(
            detect_video_format_from_bytes(Path::new("clip.dat"), Some(WEBM_HEAD)),
            Some("WebM")
        );
        // Non-video types never classify as video, even with a video suffix.
        assert_eq!(
            detect_video_format_from_bytes(Path::new("audio.mp4"), Some(M4A_HEAD)),
            None
        );
        assert_eq!(
            detect_video_format_from_bytes(Path::new("photo.mp4"), Some(HEIC_HEAD)),
            None
        );
        assert_eq!(
            detect_video_format_from_bytes(Path::new("fake.mp4"), Some(PNG_HEAD)),
            None
        );
        // Corrupt video keeps extension fallback so it opens the read-only card.
        assert_eq!(
            detect_video_format_from_bytes(Path::new("broken.mkv"), Some(b"damaged-header")),
            Some("MKV")
        );

        let dir = std::env::temp_dir().join(format!("omni-video-route-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Every recognized video container routes to the Video viewer tab
        // (#407) — never the paged metadata card.
        for (name, _head, container) in [
            ("movie.mp4", MP4_HEAD, MP4_HEAD),
            ("clip.mov", MOV_HEAD, MOV_HEAD),
            ("clip.m4v", M4V_HEAD, M4V_HEAD),
            ("clip.webm", WEBM_HEAD, WEBM_HEAD),
            ("clip.mkv", MKV_HEAD, MKV_HEAD),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, container).unwrap();
            assert_eq!(
                file_route(&path),
                FileRoute::Viewer(ViewerKind::Video),
                "{name} must route to the Video viewer"
            );
        }
        // Corrupt-header video keeps the extension fallback and still routes
        // to the Video tab.
        let corrupt = dir.join("broken.webm");
        std::fs::write(&corrupt, b"not-ebml").unwrap();
        assert_eq!(file_route(&corrupt), FileRoute::Viewer(ViewerKind::Video));
        // M4A audio content misnamed .mp4 keeps its audio route.
        let m4a_as_mp4 = dir.join("audio.mp4");
        std::fs::write(&m4a_as_mp4, M4A_HEAD).unwrap();
        assert_eq!(
            file_route(&m4a_as_mp4),
            FileRoute::Viewer(ViewerKind::Audio)
        );
        let png_as_mp4 = dir.join("fake.mp4");
        std::fs::write(&png_as_mp4, PNG_HEAD).unwrap();
        assert_eq!(
            file_route(&png_as_mp4),
            FileRoute::Viewer(ViewerKind::Image)
        );

        // The persisted media state for a video tab carries no playback
        // state (unlike `MediaState::Audio`) and round-trips as-is.
        let state = MediaState::for_kind(ViewerKind::Video);
        assert_eq!(state, MediaState::Video {});
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(
            serde_json::from_str::<MediaState>(&json).unwrap(),
            MediaState::Video {}
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ai_pset_and_ofd_files_route_to_pdf_viewer_or_readonly_inspection() {
        // PDF-compatible Adobe Illustrator (#435): a leading %PDF stream opens
        // the PDF viewer regardless of the .ai extension.
        assert_eq!(
            detect_kind_from_bytes(Path::new("logo.ai"), Some(PDF_HEAD)),
            Some(ViewerKind::Pdf)
        );
        let dir = std::env::temp_dir().join(format!("omni-bundle-route-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ai_pdf = dir.join("logo.ai");
        std::fs::write(&ai_pdf, PDF_HEAD).unwrap();
        assert_eq!(file_route(&ai_pdf), FileRoute::Viewer(ViewerKind::Pdf));

        // Illustrator PostScript without an embedded PDF stream gets read-only
        // pager inspection (a clear notice) instead of a blank PDF page or the
        // raw editor.
        const PS_AI_HEAD: &[u8] = b"%!PS-Adobe-3.0\n%%Creator: Adobe Illustrator(R) 24.0\n";
        assert_eq!(
            detect_kind_from_bytes(Path::new("legacy.ai"), Some(PS_AI_HEAD)),
            None
        );
        let ai_ps = dir.join("legacy.ai");
        std::fs::write(&ai_ps, PS_AI_HEAD).unwrap();
        assert_eq!(file_route(&ai_ps), FileRoute::Paged);

        // PSET printer presets (#435) get structured plist/XML inspection no
        // matter what bytes they hold: XML plist, binary plist or garbage.
        let pset_xml = dir.join("presets.pset");
        std::fs::write(
            &pset_xml,
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict/></plist>",
        )
        .unwrap();
        assert_eq!(file_route(&pset_xml), FileRoute::Paged);
        let pset_binary = dir.join("binary.pset");
        std::fs::write(&pset_binary, b"bplist00\x00").unwrap();
        assert_eq!(file_route(&pset_binary), FileRoute::Paged);
        let pset_garbage = dir.join("damaged.pset");
        std::fs::write(&pset_garbage, b"\x00\x01not-a-plist").unwrap();
        assert_eq!(file_route(&pset_garbage), FileRoute::Paged);

        // OFD fixed-layout packages (#435) open under the pager's bounded
        // container inspection, malformed content included.
        const ZIP_HEAD: &[u8] = b"PK\x03\x04placeholder";
        let ofd_zip = dir.join("doc.ofd");
        std::fs::write(&ofd_zip, ZIP_HEAD).unwrap();
        assert_eq!(file_route(&ofd_zip), FileRoute::Paged);
        let ofd_bad = dir.join("broken.ofd");
        std::fs::write(&ofd_bad, b"garbage-not-a-zip").unwrap();
        assert_eq!(file_route(&ofd_bad), FileRoute::Paged);

        // Regular text keeps the editor; PDF keeps the PDF viewer.
        let plain = dir.join("notes.txt");
        std::fs::write(&plain, b"hello").unwrap();
        assert_eq!(file_route(&plain), FileRoute::Editor);
        let pdf = dir.join("manual.pdf");
        std::fs::write(&pdf, PDF_HEAD).unwrap();
        assert_eq!(file_route(&pdf), FileRoute::Viewer(ViewerKind::Pdf));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codec_honesty_classifies_av_playable_containers() {
        // #408: only the ISO-BMFF family hands its file URL to AVFoundation.
        assert!(av_playable_video_container(Some("MP4")));
        assert!(av_playable_video_container(Some("MOV")));
        assert!(av_playable_video_container(Some("M4V")));
        // MKV and WebM open the same viewer but stay on the
        // unsupported-container card.
        assert!(!av_playable_video_container(Some("MKV")));
        assert!(!av_playable_video_container(Some("WebM")));
        // Unprobed or unrecognized containers are not attachable either.
        assert!(!av_playable_video_container(None));
        assert!(!av_playable_video_container(Some("AVI")));
    }

    #[test]
    fn apng_animation_metadata_reports_frames_duration_and_loops() {
        fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut out = (data.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&[0; 4]); // CRC is not checked by the probe
            out
        }
        fn fctl(numerator: u16, denominator: u16) -> Vec<u8> {
            let mut data = vec![0; 26];
            data[20..22].copy_from_slice(&numerator.to_be_bytes());
            data[22..24].copy_from_slice(&denominator.to_be_bytes());
            chunk(b"fcTL", &data)
        }
        let mut ihdr = vec![0; 13];
        ihdr[9] = 6; // RGBA
        let mut actl = 2u32.to_be_bytes().to_vec();
        actl.extend_from_slice(&3u32.to_be_bytes());
        let bytes = [
            b"\x89PNG\r\n\x1a\n".to_vec(),
            chunk(b"IHDR", &ihdr),
            chunk(b"acTL", &actl),
            fctl(1, 4),
            chunk(b"IDAT", &[0]),
            // A zero denominator means hundredths of a second.
            fctl(50, 0),
            chunk(b"fdAT", &[0]),
            chunk(b"IEND", &[]),
        ]
        .concat();
        let info = inspect_apng_bytes(&bytes).expect("apng");
        assert_eq!(info.frame_count, 2);
        assert_eq!(info.duration_ms, Some(750));
        assert_eq!(info.loop_mode, Some(AnimationLoop::Finite(3)));
        assert_eq!(info.has_alpha, Some(true));
        assert!(info.is_animated());
        // A plain PNG is not an animation.
        let plain = [
            b"\x89PNG\r\n\x1a\n".to_vec(),
            chunk(b"IHDR", &ihdr),
            chunk(b"IDAT", &[0]),
        ]
        .concat();
        assert_eq!(inspect_apng_bytes(&plain), None);
    }

    #[test]
    fn gif_animation_metadata_extracts_frames_duration_loops_and_palette() {
        // Minimal 2-frame GIF89a with a 4-color global palette, NETSCAPE2.0
        // infinite loop, transparency on frame 1, and delays 100ms + 250ms.
        let mut gif = Vec::new();
        gif.extend_from_slice(b"GIF89a");
        gif.extend_from_slice(&[1, 0, 1, 0, 0x81, 0, 0]); // 1x1, GCT flag + 4 colors (N=1)
        gif.extend_from_slice(&[0u8; 4 * 3]); // 4 RGB palette entries
        // NETSCAPE2.0 application extension: infinite loop (0)
        gif.extend_from_slice(&[0x21, 0xFF, 11]);
        gif.extend_from_slice(b"NETSCAPE2.0");
        gif.extend_from_slice(&[3, 1, 0, 0, 0]);
        // Frame 1: GCE delay=10 (100ms), transparent flag=1
        gif.extend_from_slice(&[0x21, 0xF9, 4, 0x01, 10, 0, 0, 0]);
        gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]); // image descriptor
        gif.extend_from_slice(&[2, 2, 0x4C, 0x01, 0]); // LZW min + 1 sub-block + terminator
        // Frame 2: GCE delay=25 (250ms), opaque
        gif.extend_from_slice(&[0x21, 0xF9, 4, 0x00, 25, 0, 0, 0]);
        gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        gif.extend_from_slice(&[2, 2, 0x4C, 0x01, 0]);
        gif.push(0x3B); // trailer

        let meta = inspect_gif_bytes(&gif).expect("valid animated gif");
        assert_eq!(meta.frame_count, 2);
        assert!(!meta.frame_count_capped);
        assert!(meta.is_animated());
        assert_eq!(meta.duration_ms, Some(350));
        assert_eq!(meta.loop_mode, Some(AnimationLoop::Infinite));
        assert_eq!(meta.palette_colors, Some(4));
        assert_eq!(meta.has_alpha, Some(true));
        let rows = meta.inspector_rows();
        assert!(rows.contains(&("Frames".into(), "2".into())));
        assert!(rows.contains(&("Duration".into(), "350 ms".into())));
        assert!(rows.contains(&("Loop".into(), "Infinite".into())));
        assert!(rows.contains(&("Palette".into(), "4 colors".into())));

        // Corrupt/non-GIF returns None without panicking.
        assert_eq!(inspect_gif_bytes(b"not a gif"), None);
        assert_eq!(inspect_gif_bytes(b"GIF89a\x01\x00"), None);
    }

    #[test]
    fn webp_animation_metadata_extracts_frames_duration_loops_and_flags() {
        fn chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(fourcc);
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                out.push(0);
            }
            out
        }
        fn wrap_webp(chunks: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"RIFF");
            out.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
            out.extend_from_slice(b"WEBP");
            out.extend_from_slice(chunks);
            out
        }

        // Animated WebP: VP8X (ICC + Alpha + Animation), ANIM (3 loops), 2 ANMF frames (400ms + 850ms).
        let mut body = Vec::new();
        let mut vp8x = [0u8; 10];
        vp8x[0] = 0x20 | 0x10 | 0x02;
        body.extend_from_slice(&chunk(b"VP8X", &vp8x));
        body.extend_from_slice(&chunk(b"ANIM", &[0, 0, 0, 0, 3, 0]));
        let mut f1 = vec![0u8; 20];
        f1[12] = (400 & 0xFF) as u8;
        f1[13] = ((400 >> 8) & 0xFF) as u8;
        f1[16..20].copy_from_slice(b"VP8L");
        let mut f2 = vec![0u8; 20];
        f2[12] = (850 & 0xFF) as u8;
        f2[13] = ((850 >> 8) & 0xFF) as u8;
        f2[16..20].copy_from_slice(b"VP8L");
        body.extend_from_slice(&chunk(b"ANMF", &f1));
        body.extend_from_slice(&chunk(b"ANMF", &f2));

        let webp = wrap_webp(&body);
        let meta = inspect_webp_bytes(&webp).expect("valid animated webp");
        assert_eq!(meta.frame_count, 2);
        assert!(meta.is_animated());
        assert_eq!(meta.duration_ms, Some(1250));
        assert_eq!(meta.loop_mode, Some(AnimationLoop::Finite(3)));
        assert_eq!(meta.lossless, Some(true));
        assert_eq!(meta.has_alpha, Some(true));
        assert!(meta.has_icc);
        let rows = meta.inspector_rows();
        assert!(rows.contains(&("Frames".into(), "2".into())));
        assert!(rows.contains(&("Duration".into(), "1.25 s".into())));
        assert!(rows.contains(&("Loop".into(), "3 times".into())));
        assert!(rows.contains(&("Encoding".into(), "Lossless".into())));
        assert!(rows.contains(&("Color Profile".into(), "Embedded ICC".into())));

        // Static lossy WebP.
        let static_webp = wrap_webp(&chunk(b"VP8 ", &[0u8; 16]));
        let static_meta = inspect_webp_bytes(&static_webp).expect("static webp");
        assert_eq!(static_meta.frame_count, 1);
        assert!(!static_meta.is_animated());
        assert_eq!(static_meta.lossless, Some(false));
        assert_eq!(static_meta.duration_ms, None);
    }

    #[test]
    fn svg_extension_with_binary_magic_stays_out_of_the_svg_viewer() {
        // Known binary magic wins over a misnamed `.svg` extension: PNG/HEIC
        // content is still routed by its real format; PDF stays None (never
        // the SVG image viewer).
        assert_eq!(
            detect_image_format_from_bytes(Path::new("fake.svg"), Some(PNG_HEAD)),
            Some("PNG")
        );
        assert_eq!(
            detect_image_format_from_bytes(Path::new("fake.svg"), Some(PDF_HEAD)),
            None
        );
        assert_eq!(
            detect_image_format_from_bytes(Path::new("fake.svg"), Some(HEIC_HEAD)),
            Some("HEIC")
        );

        // Text and SVG preambles keep the .svg classification.
        assert_eq!(
            detect_image_format_from_bytes(
                Path::new("a.svg"),
                Some(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>")
            ),
            Some("SVG")
        );
    }

    #[test]
    fn svg_preamble_sniffing_accepts_headers_and_rejects_binary() {
        assert!(looks_like_svg_preamble(
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"
        ));
        assert!(looks_like_svg_preamble(b"<?xml version=\"1.0\"?><svg/>"));
        assert!(looks_like_svg_preamble(b"\xEF\xBB\xBF<svg/>"));
        assert!(looks_like_svg_preamble(b"\xFF\xFE<svg/>"));
        assert!(looks_like_svg_preamble(b"\n  \t <svg/>"));
        assert!(looks_like_svg_preamble(
            b"<!-- generated icon --><svg viewBox=\"0 0 8 8\"/>"
        ));
        assert!(looks_like_svg_preamble(
            b"<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\"><svg/>"
        ));
        assert!(!looks_like_svg_preamble(PNG_HEAD));
        assert!(!looks_like_svg_preamble(PDF_HEAD));
        assert!(!looks_like_svg_preamble(b""));
    }

    #[test]
    fn prepare_svg_rejects_non_svg_roots_cap_and_malformed_xml() {
        // Non-SVG XML root rejected cleanly.
        let err = prepare_svg_for_render("<?xml version=\"1.0\"?><project/>").unwrap_err();
        assert!(err.message.contains("project"), "got: {}", err.message);
        assert_eq!((err.line, err.col), (1, 1));

        // Malformed XML keeps exact line/column diagnostics (parity with
        // inspect_svg's xml_error).
        let broken = "<svg>\n  <rect\n</svg>";
        let err = prepare_svg_for_render(broken).unwrap_err();
        let inspected = inspect_svg(broken).xml_error.expect("parity error");
        assert_eq!(err, inspected);

        // Oversized source rejected at the 4 MiB cap.
        let big = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\">{}</svg>",
            " ".repeat(MAX_SVG_INSPECT_BYTES)
        );
        let err = prepare_svg_for_render(&big).unwrap_err();
        assert!(err.message.contains("4 MiB"));

        // Valid source passes through unchanged.
        let ok = prepare_svg_for_render(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"/>",
        )
        .unwrap();
        assert_eq!(
            ok.text,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"/>"
        );
    }

    #[test]
    fn prepare_svg_injects_missing_xmlns_in_memory_only() {
        let cases = [
            "<svg width=\"8\" height=\"8\"/>",
            "<?xml version=\"1.0\"?>\n<svg width=\"8\" height=\"8\"/>",
        ];
        for src in cases {
            let prepared = prepare_svg_for_render(src).unwrap();
            assert!(
                prepared
                    .text
                    .contains("<svg xmlns=\"http://www.w3.org/2000/svg\""),
                "missing xmlns must be injected into: {}",
                prepared.text
            );
            assert!(
                prepared.text.contains("width=\"8\" height=\"8\"/>"),
                "existing attributes preserved in: {}",
                prepared.text
            );
        }
        // Self-closing tag form also gets the namespace.
        let prepared = prepare_svg_for_render("<svg/>").unwrap();
        assert_eq!(prepared.text, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>");
    }

    #[test]
    fn svg_raster_planner_rounds_clamps_and_reports_cap() {
        // Sub-pixel sizes round up to at least 1x1 px.
        assert_eq!(clamp_svg_logical_size(0.2, 0.4), (1, 1));
        assert_eq!(clamp_svg_logical_size(15.6, 0.0), (16, 1));
        assert_eq!(clamp_svg_logical_size(f64::NAN, 12.0), (1, 12));

        // Initial 2x Retina target.
        assert_eq!(plan_svg_raster_target((16, 16), 2.0).0, (32, 32));
        assert!(!plan_svg_raster_target((16, 16), 2.0).1);

        // Bounded to 1..=8192.
        let (target, capped) = plan_svg_raster_target((20000, 3), 2.0);
        assert_eq!(target, (SVG_RASTER_MAX_PX, 6));
        assert!(capped, "capped axis reports downsampling");
        assert_eq!(plan_svg_raster_target((1, 1), 2.0).0, (2, 2));
    }

    #[test]
    fn svg_zoom_planner_scales_by_zoom_and_preserves_aspect() {
        // 12x12 at 100% zoom plans a 2x Retina target.
        assert_eq!(
            plan_svg_zoom_raster_target((12, 12), 1.0, (800., 600.)),
            ((24, 24), false)
        );
        // 100x50 at 4x zoom: 800x400, aspect preserved exactly.
        let (target, capped) = plan_svg_zoom_raster_target((100, 50), 4.0, (800., 600.));
        assert_eq!(target, (800, 400));
        assert!(!capped);
        // Fractional targets round consistently on both axes.
        let (target, _) = plan_svg_zoom_raster_target((10, 6), 1.3, (800., 600.));
        assert_eq!(target, (26, 16));
    }

    #[test]
    fn svg_zoom_planner_caps_aspect_preserved_within_8192() {
        // 2000x1000 at 8x zoom would be 32000x16000; both axes shrink by the
        // same factor so the aspect ratio survives the 8192 cap.
        let (target, capped) = plan_svg_zoom_raster_target((2000, 1000), 8.0, (800., 600.));
        assert!(capped);
        assert_eq!(target.0, SVG_RASTER_MAX_PX);
        let expected_h = (1000.0 * 8.0 * SVG_RASTER_SCALE * (8192.0 / 32000.0)).round() as u32;
        assert_eq!(target.1, expected_h);
        assert!(
            (target.0 as f64 / target.1 as f64 - 2.0).abs() < 0.01,
            "aspect ratio preserved: {target:?}"
        );
        // Nothing may exceed the Metal texture limit.
        assert!(target.0 <= SVG_RASTER_MAX_PX && target.1 <= SVG_RASTER_MAX_PX);
    }

    #[test]
    fn svg_zoom_planner_falls_back_to_fit_for_invalid_zoom() {
        // Non-finite/non-positive zoom falls back to shrink-to-fit against the
        // viewport: a 4000x2000 SVG in an 800x400 viewport fits at 0.2 -> 2x
        // Retina target 1600x800.
        for zoom in [0.0, -2.0, f64::NAN, f64::INFINITY] {
            let (target, capped) = plan_svg_zoom_raster_target((4000, 2000), zoom, (800., 400.));
            assert_eq!(target, (1600, 800), "zoom {zoom}");
            assert!(!capped);
        }
        // Non-finite viewport degrades fit_scale to 1.0 (never upscale past
        // 100%), so the target is the plain 2x Retina raster.
        let (target, capped) = plan_svg_zoom_raster_target((16, 16), 0.0, (f64::NAN, 600.));
        assert_eq!(target, (32, 32));
        assert!(!capped);
    }

    #[test]
    fn svg_inspection_reports_dimensions_elements_security_and_xml_errors() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24px" height="24px">
            <style>rect { fill: url(https://cdn.example.com/tex.png); }</style>
            <script>alert(1)</script>
            <image href="https://example.com/a.png" onload="evil()"/>
            <rect width="10" height="10"/>
        </svg>"#;
        let info = inspect_svg(svg);
        assert!(info.xml_error.is_none());
        assert_eq!(info.view_box.as_deref(), Some("0 0 24 24"));
        assert_eq!(info.width.as_deref(), Some("24px"));
        assert_eq!(info.height.as_deref(), Some("24px"));
        assert_eq!(info.element_count, 5);
        assert!(info.has_scripts);
        assert_eq!(info.external_refs.len(), 2);
        let rows = info.inspector_rows();
        assert!(rows.contains(&("viewBox".into(), "0 0 24 24".into())));
        assert!(rows.contains(&("Intrinsic Size".into(), "24px × 24px".into())));
        assert!(rows.contains(&("Scripts".into(), "Disabled in safe preview".into())));

        let broken = "<svg>\n  <rect\n</svg>";
        let err_info = inspect_svg(broken);
        let err = err_info.xml_error.expect("malformed svg must report error");
        assert!(err.line >= 2);
    }
}

#[cfg(test)]
mod imageio_classification_tests {
    use super::*;

    fn labeled(path: &str, head: &[u8]) -> Option<&'static str> {
        detect_image_format_from_bytes(Path::new(path), Some(head))
    }

    /// TIFF-variant head shared by DNG/CR2/NEF/ARW/RW2/PEF/SRW/3FR/IIQ/MOS/
    /// DCR/ERF/DXO containers.
    fn tiff_head() -> Vec<u8> {
        vec![0x49, 0x49, 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00]
    }

    fn ftyp(major: &[u8; 4]) -> Vec<u8> {
        let mut buf = vec![0x00, 0x00, 0x00, 0x18];
        buf.extend_from_slice(b"ftyp");
        buf.extend_from_slice(major);
        buf.extend_from_slice(b"\x00\x00\x00\x00mif1heic");
        buf
    }

    #[test]
    fn camera_raw_and_modern_extensions_classify_to_image_labels() {
        let cases: &[(&str, &str)] = &[
            ("photo.dng", "DNG"),
            ("photo.cr2", "CR2"),
            ("photo.cr3", "CR3"),
            ("photo.nef", "NEF"),
            ("photo.arw", "ARW"),
            ("photo.raf", "RAF"),
            ("photo.orf", "ORF"),
            ("photo.rw2", "RW2"),
            ("photo.pef", "PEF"),
            ("photo.srw", "SRW"),
            ("photo.fff", "FFF"),
            ("photo.3fr", "3FR"),
            ("photo.iiq", "IIQ"),
            ("photo.mos", "MOS"),
            ("photo.dcr", "DCR"),
            ("photo.erf", "ERF"),
            ("photo.mrw", "MRW"),
            ("photo.dxo", "DXO"),
            ("photo.jxl", "JXL"),
            ("photo.jp2", "JP2"),
            ("photo.jpf", "JP2"),
            ("photo.jpx", "JP2"),
            ("photo.j2k", "JP2"),
            ("photo.j2c", "JP2"),
            ("photo.exr", "EXR"),
            ("photo.hdr", "HDR"),
            ("photo.pic", "HDR"),
            ("photo.heifs", "HEIF"),
            ("photo.heics", "HEIC"),
            ("photo.avci", "AVIF"),
            ("photo.avcs", "AVIF"),
            ("photo.hif", "HEIF"),
            ("photo.mpo", "MPO"),
            ("photo.jpe", "JPE"),
        ];
        for (name, want) in cases {
            let got = detect_image_format_from_bytes(Path::new(name), None);
            assert_eq!(got, Some(*want), "extension {name}");
        }
        // Case-insensitive.
        assert_eq!(
            detect_image_format_from_bytes(Path::new("PHOTO.NEF"), None),
            Some("NEF")
        );
    }

    #[test]
    fn imageio_magic_classifies_modern_formats_without_extensions() {
        assert_eq!(
            labeled("jxl", &[0xFF, 0x0A, 0x00, 0x00]),
            Some("JXL"),
            "JXL raw codestream"
        );
        let jxl_container = [
            0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
        ];
        assert_eq!(
            labeled("blob", &jxl_container),
            Some("JXL"),
            "JXL container"
        );
        let jp2_container = [
            0x00, 0x00, 0x00, 0x0C, b'j', b'P', b' ', b' ', 0x0D, 0x0A, 0x87, 0x0A,
        ];
        assert_eq!(labeled("blob", &jp2_container), Some("JP2"));
        assert_eq!(
            labeled("blob", &[0xFF, 0x4F, 0xFF, 0x51, 0x00]),
            Some("JP2"),
            "raw JPEG 2000 codestream"
        );
        assert_eq!(
            labeled("blob", &[0x76, 0x2F, 0x31, 0x01, 0x00]),
            Some("EXR"),
            "OpenEXR"
        );
        assert_eq!(
            labeled("blob", b"#?RADIANCE\nFORMAT=32-bit_rle_xyze\n"),
            Some("HDR"),
            "Radiance HDR"
        );
        assert_eq!(labeled("blob", b"#?RGBE\n"), Some("HDR"));
        // Detect kind routes the same magic to the Image viewer.
        for head in [
            [0xFF, 0x0A, 0x00, 0x00].as_slice(),
            jp2_container.as_slice(),
            &[0x76, 0x2F, 0x31, 0x01, 0x00],
            b"#?RADIANCE\n".as_slice(),
        ] {
            assert_eq!(
                detect_kind_from_bytes(Path::new("blob"), Some(head)),
                Some(ViewerKind::Image),
                "head {head:?}"
            );
        }
    }

    #[test]
    fn raw_magic_identifies_containers_and_extension_refines_tiff_family() {
        // Fujifilm RAF, Minolta MRW, Olympus ORF carry self-identifying magic.
        let mut raf = b"FUJIFILMCCD-RAW 0200FF455300".to_vec();
        raf.extend_from_slice(&[0u8; 8]);
        assert_eq!(labeled("blob", &raf), Some("RAF"));
        assert_eq!(
            labeled("blob", &[0x00, b'M', b'R', b'M', 0x00]),
            Some("MRW")
        );
        assert_eq!(
            labeled("blob", &[b'I', b'I', b'R', b'O', 0x00]),
            Some("ORF")
        );
        assert_eq!(
            labeled("blob", &[b'I', b'I', b'R', b'R', 0x00]),
            Some("ORF"),
            "ORF big-endian variant"
        );
        // Canon CR3: ISO-BMFF `ftyp crx ` container.
        assert_eq!(labeled("blob", &ftyp(b"crx ")), Some("CR3"));

        // TIFF magic alone stays TIFF...
        let tiff = tiff_head();
        assert_eq!(labeled("photo.tif", &tiff), Some("TIFF"));
        assert_eq!(labeled("photo.tiff", &tiff), Some("TIFF"));
        // ...but refines to the RAW subtype with a recognized RAW extension.
        assert_eq!(labeled("photo.nef", &tiff), Some("NEF"));
        assert_eq!(labeled("photo.dng", &tiff), Some("DNG"));
        assert_eq!(labeled("photo.cr2", &tiff), Some("CR2"));
        // And routes to the Image viewer regardless of extension presence.
        assert_eq!(
            detect_kind_from_bytes(Path::new("photo.nef"), Some(tiff.as_slice())),
            Some(ViewerKind::Image)
        );
    }

    #[test]
    fn content_still_wins_over_new_extensions_for_known_types() {
        // PNG bytes named .nef stay PNG (infer's magic wins).
        let png_head = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(labeled("photo.nef", &png_head), Some("PNG"));
        // PDF bytes named .exr are not an image.
        assert_eq!(
            labeled("photo.exr", b"%PDF-1.4\n"),
            None,
            "PDF content named .exr must not classify as an image"
        );
        // PDF content named .jxl is not an image either.
        assert_eq!(labeled("photo.jxl", b"%PDF-1.4\n"), None);
    }

    #[test]
    fn isobmff_sequence_and_still_brands_classify() {
        assert_eq!(labeled("blob", &ftyp(b"heic")), Some("HEIC"));
        assert_eq!(
            labeled("blob", &ftyp(b"hevs")),
            Some("HEIC"),
            "HEIF sequence"
        );
        assert_eq!(
            labeled("blob", &ftyp(b"hevf")),
            Some("HEIC"),
            "HEIF sequence frame"
        );
        assert_eq!(labeled("blob", &ftyp(b"avci")), Some("AVIF"), "AVC still");
        assert_eq!(
            labeled("blob", &ftyp(b"avcs")),
            Some("AVIF"),
            "AVC sequence"
        );
        assert_eq!(labeled("blob", &ftyp(b"avif")), Some("AVIF"));
        // hif extension maps to HEIF, so mif1+hif still routes like before.
        assert_eq!(
            detect_image_format_from_bytes(Path::new("photo.hif"), Some(&ftyp(b"mif1"))),
            Some("HEIF")
        );
    }

    /// Canon RAW routes to the Image viewer, never the editor (#422 review):
    /// CR2 by magic, CRW by its `HEAPCCDR` header, and the extension-only
    /// RAW subtypes of the #422 spec list that ImageIO decodes.
    #[test]
    fn canon_and_extension_only_raw_routes_to_the_image_viewer() {
        // CR2: little-endian TIFF magic with the CR2 version bytes at 8..11.
        let cr2: &[u8] = &[
            0x49, 0x49, 0x2A, 0x00, 0x10, 0x00, 0x00, 0x00, 0x43, 0x52, 0x02, 0x00,
        ];
        assert_eq!(labeled("photo.cr2", cr2), Some("CR2"));
        assert_eq!(labeled("blob", cr2), Some("CR2"));
        assert_eq!(
            detect_kind_from_bytes(Path::new("photo.cr2"), Some(cr2)),
            Some(ViewerKind::Image)
        );
        // CRW: `II*\0` followed by the `HEAPCCDR` heap marker — `infer` has
        // no rule for it, so the ImageIO magic set must own it.
        let crw: &[u8] = b"II\x2a\x00HEAPCCDRrest-of-heap";
        assert_eq!(labeled("photo.crw", crw), Some("CRW"));
        assert_eq!(labeled("blob", crw), Some("CRW"));
        assert_eq!(
            detect_kind_from_bytes(Path::new("blob"), Some(crw)),
            Some(ViewerKind::Image)
        );
        // A corrupt CRW still routes to the Image viewer's error card, never
        // the editor, purely by extension.
        assert_eq!(
            detect_kind_from_bytes(Path::new("broken.crw"), Some(b"not-a-raw".as_slice())),
            Some(ViewerKind::Image)
        );
        // Extension-only TIFF-family subtypes from the spec list.
        let tiff: &[u8] = &[0x49, 0x49, 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00];
        for ext in ["nrw", "nefx", "srf", "sr2", "raw", "rwl", "axr"] {
            assert_eq!(
                labeled(&format!("photo.{ext}"), tiff),
                Some(
                    raw_format_from_extension(ext).expect("spec RAW extension must be recognized")
                ),
                "{ext} must route as a RAW subtype"
            );
            assert_eq!(
                detect_kind_from_bytes(Path::new(&format!("photo.{ext}")), Some(tiff)),
                Some(ViewerKind::Image),
                "{ext} must route to the Image viewer"
            );
        }
        // Plain TIFF keeps its label: adding spec extensions must not hijack
        // ordinary .tif files into RAW labels.
        assert_eq!(labeled("photo.tiff", tiff), Some("TIFF"));
    }

    #[test]
    fn jpeg_variants_mpo_jpe_and_apple_raw_keep_their_labels() {
        let jpeg_head = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00,
        ];
        // Plain JPEG bytes keep JPEG.
        assert_eq!(labeled("photo.jpg", &jpeg_head), Some("JPEG"));
        // MPO (multi-picture JPEG container) keeps its own label.
        assert_eq!(labeled("photo.mpo", &jpeg_head), Some("MPO"));
        assert_eq!(
            detect_kind_from_bytes(Path::new("photo.mpo"), Some(&jpeg_head)),
            Some(ViewerKind::Image)
        );
        // .jpe alias keeps its label so it routes through the seam.
        assert_eq!(labeled("photo.jpe", &jpeg_head), Some("JPE"));
        // Apple Raw JPEG: JPEG container carrying Apple's raw payload.
        let mut apple_raw = jpeg_head.to_vec();
        apple_raw.extend_from_slice(b"\x00\x00AppleRaw  \x00\x01\x02\x03");
        assert_eq!(labeled("photo.jpg", &apple_raw), Some("RAW"));
        assert_eq!(labeled("blob", &apple_raw), Some("RAW"));
        assert_eq!(
            detect_kind_from_bytes(Path::new("photo.jpg"), Some(apple_raw.as_slice())),
            Some(ViewerKind::Image)
        );
    }

    #[test]
    fn seam_format_labels_drive_the_decode_route() {
        for label in [
            "HEIC", "HEIF", "AVIF", "JXL", "JP2", "EXR", "HDR", "MPO", "JPE", "RAW", "DNG", "CR2",
            "CR3", "NEF", "ARW", "RAF", "ORF", "RW2", "PEF", "SRW", "FFF", "3FR", "IIQ", "MOS",
            "DCR", "ERF", "MRW", "DXO",
        ] {
            assert!(
                is_imageio_decode_format(label),
                "{label} must decode through the seam"
            );
        }
        for label in ["PNG", "JPEG", "WebP", "GIF", "BMP", "TIFF", "SVG"] {
            assert!(
                !is_imageio_decode_format(label),
                "{label} must keep its existing decode path"
            );
        }
    }

    /// #431 design, icon, GPU texture, and legacy raster formats: every new
    /// extension classifies into the Image viewer with its own label, and every
    /// new label routes through the platform decode seam.
    #[test]
    fn design_icon_gpu_and_legacy_extensions_classify_to_image_labels() {
        let cases: &[(&str, &str)] = &[
            ("art.psd", "PSD"),
            ("icon.icns", "ICNS"),
            ("icon.ico", "ICO"),
            ("photo.tga", "TGA"),
            ("render.sgi", "SGI"),
            ("render.rgb", "SGI"),
            ("bits.pbm", "PBM"),
            ("gray.pgm", "PGM"),
            ("color.ppm", "PPM"),
            ("float.pfm", "PFM"),
            ("cursor.xbm", "XBM"),
            ("surface.dib", "DIB"),
            ("tex.ktx", "KTX"),
            ("tex.ktx2", "KTX2"),
            ("tex.dds", "DDS"),
            ("tex.astc", "ASTC"),
            ("tex.pvr", "PVR"),
            ("clip.pict", "PICT"),
            ("clip.pct", "PICT"),
            ("mac.pntg", "PNTG"),
            ("photo.fpx", "FPX"),
            ("sheet.fax", "FAX"),
        ];
        for (name, want) in cases {
            let got = detect_image_format_from_bytes(Path::new(name), None);
            assert_eq!(got, Some(*want), "extension {name}");
            assert!(
                is_imageio_decode_format(got.expect("label")),
                "{name} must decode through the seam"
            );
            assert_eq!(
                detect_kind_from_bytes(Path::new(name), None),
                Some(ViewerKind::Image),
                "kind for {name}"
            );
        }
        // Case-insensitive.
        assert_eq!(
            detect_image_format_from_bytes(Path::new("ICON.ICO"), None),
            Some("ICO")
        );
    }

    /// Content-first magic detection for the #431 set: extensionless (or
    /// misnamed) files whose bytes carry a defined signature classify by
    /// content.
    #[test]
    fn design_gpu_and_legacy_magic_classifies_without_extensions() {
        // PSD / Photoshop.
        assert_eq!(
            labeled("blob", b"8BPS\x00\x01\x00\x00\x00\x00\x00\x00"),
            Some("PSD")
        );
        // Apple ICNS.
        assert_eq!(labeled("blob", b"icns\x00\x00\x10\x00"), Some("ICNS"));
        // ICO via infer's icon magic.
        assert_eq!(
            labeled("blob", &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00]),
            Some("ICO")
        );
        // Khronos KTX and KTX2.
        assert_eq!(
            labeled(
                "blob",
                &[
                    0xAB, b'K', b'T', b'X', b' ', b'1', b'1', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A
                ]
            ),
            Some("KTX")
        );
        assert_eq!(
            labeled(
                "blob",
                &[
                    0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A
                ]
            ),
            Some("KTX2")
        );
        // DirectDraw Surface: signature plus a full 128-byte header.
        let mut dds = b"DDS ".to_vec();
        dds.resize(128, 0);
        assert_eq!(labeled("blob", &dds), Some("DDS"));
        // ASTC magic.
        assert_eq!(
            labeled("blob", &[0x13, 0xAB, 0xA1, 0x5C, 0x00]),
            Some("ASTC")
        );
        // PowerVR (v3 signature; the legacy v2 header stores the same bytes
        // little-endian at offset 0).
        assert_eq!(labeled("blob", b"PVR\x03\x00\x00\x00\x00"), Some("PVR"));
        // Silicon Graphics RGB.
        assert_eq!(
            labeled("blob", &[0x01, 0xDA, 0x00, 0x01, 0x00, 0x00]),
            Some("SGI")
        );
        // Netpbm family: P1..P6 with a whitespace separator, PFM via PF/Pf.
        assert_eq!(labeled("blob", b"P1\n4 2\n"), Some("PBM"));
        assert_eq!(labeled("blob", b"P4\n4 2\n"), Some("PBM"));
        assert_eq!(labeled("blob", b"P2\n4 2\n"), Some("PGM"));
        assert_eq!(labeled("blob", b"P5\n4 2\n"), Some("PGM"));
        assert_eq!(labeled("blob", b"P3\n4 2\n"), Some("PPM"));
        assert_eq!(labeled("blob", b"P6\n4 2\n"), Some("PPM"));
        assert_eq!(labeled("blob", b"PF\n4 2\n"), Some("PFM"));
        assert_eq!(labeled("blob", b"Pf\n4 2\n"), Some("PFM"));
        // MacPaint: "PNTG" at the fixed header offset 74.
        let mut pntg = vec![0u8; 78];
        pntg[74..78].copy_from_slice(b"PNTG");
        assert_eq!(labeled("blob", &pntg), Some("PNTG"));
        // QuickDraw PICT v2: Header op 0x0011 + VersionOp 0x02FF after the
        // 512-byte reserved header.
        let mut pict = vec![0u8; 526];
        pict[512..516].copy_from_slice(&[0x00, 0x11, 0x02, 0xFF]);
        assert_eq!(labeled("blob", &pict), Some("PICT"));
        // XBM: a text bitmap with the `#define …_width` shape.
        assert_eq!(
            labeled("blob", b"#define blob_width 8\n#define blob_height 8\n"),
            Some("XBM")
        );
        // Each magic also routes to the Image viewer kind.
        for head in [
            b"8BPS\x00\x01\x00\x00\x00\x00\x00\x00".as_slice(),
            b"icns\x00\x00\x10\x00".as_slice(),
            &[0x00u8, 0x00, 0x01, 0x00, 0x01, 0x00],
            &[
                0xAB, b'K', b'T', b'X', b' ', b'1', b'1', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
            ],
            &[0x13, 0xAB, 0xA1, 0x5C, 0x00],
            b"P1\n4 2\n".as_slice(),
            pntg.as_slice(),
            pict.as_slice(),
        ] {
            assert_eq!(
                detect_kind_from_bytes(Path::new("blob"), Some(head)),
                Some(ViewerKind::Image),
                "head {head:?}"
            );
        }
    }

    /// Misnamed-extension precedence holds for the #431 set: known binary
    /// magic wins over a misnamed extension, and non-image content named with
    /// a #431 extension never opens the image viewer.
    #[test]
    fn new_format_content_wins_over_misnamed_extensions() {
        // PNG bytes named .psd stay PNG.
        let png_head = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(labeled("art.psd", &png_head), Some("PNG"));
        // PSD bytes named .png are still PSD (magic wins).
        assert_eq!(
            labeled("art.png", b"8BPS\x00\x01\x00\x00\x00\x00\x00\x00"),
            Some("PSD")
        );
        // KTX bytes named .png classify by content.
        let ktx = [
            0xAB, b'K', b'T', b'X', b' ', b'1', b'1', 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
        ];
        assert_eq!(labeled("tex.png", &ktx), Some("KTX"));
        // PDF content named with #431 extensions is not an image.
        for name in ["art.psd", "tex.ktx", "clip.pict", "photo.fax"] {
            assert_eq!(
                labeled(name, b"%PDF-1.4\n"),
                None,
                "PDF content named {name} must not classify as an image"
            );
            assert_eq!(
                detect_kind_from_bytes(Path::new(name), Some(b"%PDF-1.4\n".as_slice())),
                Some(ViewerKind::Pdf),
                "PDF content named {name} must not open the Image viewer"
            );
        }
        // Damaged (unrecognizable) bytes keep the extension fallback so the
        // image viewer's error card still opens.
        assert_eq!(
            labeled("art.psd", b"not-a-valid-header"),
            Some("PSD"),
            "corrupt PSD bytes keep the extension fallback"
        );
    }

    /// Signature-less formats (TGA/DIB/FPX/FAX) classify by extension only;
    /// their unrecognizable bytes still fall back to the extension label.
    #[test]
    fn signature_less_formats_fall_back_to_extensions() {
        for (name, want) in [
            ("photo.tga", "TGA"),
            ("surface.dib", "DIB"),
            ("photo.fpx", "FPX"),
            ("sheet.fax", "FAX"),
        ] {
            assert_eq!(
                labeled(name, b"unrecognizable-bytes"),
                Some(want),
                "damaged {name} keeps its extension label"
            );
        }
        // A text file with a random extension never becomes an image.
        assert_eq!(labeled("notes.foo", b"plain text"), None);
    }
}

#[cfg(test)]
mod animation_probe_tests {
    use super::*;

    struct Counted(u64);

    impl Read for Counted {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            // An endless JPEG.
            for (at, byte) in buf.iter_mut().enumerate() {
                *byte = [0xFF, 0xD8, 0xFF, 0xE0].get(at).copied().unwrap_or(0);
            }
            self.0 += buf.len() as u64;
            Ok(buf.len())
        }
    }

    #[test]
    fn a_format_that_cannot_animate_is_settled_by_its_magic() {
        let mut jpeg = Counted(0);
        assert!(read_animation_candidate(&mut jpeg).is_none());
        assert!(jpeg.0 <= 64, "read {} bytes", jpeg.0);
    }
}
