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
    Json,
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

    /// Fit-page scale factor: fit the whole content box inside the viewport
    /// (width and height), never upscaling past 1.0 (100%).
    pub fn fit_page_scale(content_w: f64, content_h: f64, view_w: f64, view_h: f64) -> f64 {
        if content_w <= 0.0
            || content_h <= 0.0
            || view_w <= 0.0
            || view_h <= 0.0
            || !content_w.is_finite()
            || !content_h.is_finite()
            || !view_w.is_finite()
            || !view_h.is_finite()
        {
            return 1.0;
        }
        (view_w / content_w).min(view_h / content_h).min(1.0)
    }

    /// Effective scale for a fit-page viewport: explicit scale wins; otherwise
    /// the whole content box is fitted inside `(view_w, view_h)`.
    pub fn effective_page_scale(
        &self,
        content_w: f64,
        content_h: f64,
        view_w: f64,
        view_h: f64,
    ) -> f64 {
        match self.scale {
            Some(scale) => Self::clamp_scale(scale),
            None => Self::fit_page_scale(content_w, content_h, view_w, view_h),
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum MediaState {
    Image {
        #[serde(default)]
        zoom: ZoomState,
    },
    Pdf {
        #[serde(default)]
        zoom: ZoomState,
        #[serde(default)]
        page: u32,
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
    /// DOCX reading view.
    Doc {
        #[serde(default)]
        zoom: ZoomState,
    },
    /// Markdown reading preview; nothing to persist yet.
    Markdown {},
    /// JSON structure tree, opened only via the "Show JSON Tree" palette
    /// command; nothing to persist. `.json` files never classify as `Json`
    /// in `detect_kind` — the editor owns them.
    Json {},
}

impl Default for MediaState {
    fn default() -> Self {
        Self::Image {
            zoom: ZoomState::default(),
        }
    }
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
            },
            ViewerKind::Pdf => Self::Pdf {
                zoom: ZoomState::default(),
                page: 0,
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
            },
            ViewerKind::Markdown => Self::Markdown {},
            ViewerKind::Json => Self::Json {},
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
            Self::Json { .. } => ViewerKind::Json,
        }
    }

    pub fn is_valid(&self) -> bool {
        match self {
            // Any sheet index is structurally valid; stale indices are clamped to
            // the workbook's sheet count when the viewer loads. Any audio position
            // is valid too; stale positions are clamped to the duration on load.
            Self::Image { zoom }
            | Self::Pdf { zoom, .. }
            | Self::Sheet { zoom, .. }
            | Self::Doc { zoom } => zoom.is_valid(),
            Self::Audio { speed, .. } => {
                speed.is_finite() && (MIN_AUDIO_SPEED..=MAX_AUDIO_SPEED).contains(speed)
            }
            Self::Markdown { .. } | Self::Json { .. } => true,
        }
    }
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
    } else {
        None
    }
}

fn image_format_from_mime(mime: &str, ext_format: Option<&'static str>) -> Option<&'static str> {
    match mime {
        "image/png" => Some("PNG"),
        "image/jpeg" => Some("JPEG"),
        "image/webp" => Some("WebP"),
        "image/gif" => Some("GIF"),
        "image/bmp" => Some("BMP"),
        "image/tiff" => Some("TIFF"),
        // XML-prefixed SVGs match infer's `text/xml` rule; keep SVG only for `.svg`.
        "text/xml" if ext_format == Some("SVG") => Some("SVG"),
        // Known non-v1 types (HEIC, PDF, archives, executables, etc.) keep existing behavior.
        _ => None,
    }
}

/// Classify a v1 image format using extension first, then `infer` magic-byte
/// sniffing as the deciding/correcting step.
pub fn detect_image_format_from_bytes(path: &Path, head: Option<&[u8]>) -> Option<&'static str> {
    let ext_format = format_from_extension(path);
    let Some(buf) = head else {
        return ext_format;
    };
    match infer::get(buf) {
        Some(ty) => image_format_from_mime(ty.mime_type(), ext_format),
        None => ext_format,
    }
}

fn is_pdf_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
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
    } else {
        None
    }
}

/// Word document label used by the inspector, from the extension only. Legacy
/// binary `.doc` stays out of scope and maps to `None`.
pub fn doc_format_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    ext.eq_ignore_ascii_case("docx").then_some("DOCX")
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

/// `infer` reports the Word OOXML type (matched before its generic zip rule),
/// so docx bytes win over misnamed extensions. Legacy `application/msword`
/// (binary `.doc`) stays out of scope and never opens the doc viewer.
fn is_doc_mime(mime: &str) -> bool {
    mime == "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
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

pub fn detect_kind_from_bytes(path: &Path, head: Option<&[u8]>) -> Option<ViewerKind> {
    // Extension-only, ahead of any content sniffing.
    if markdown_format_from_extension(path).is_some() {
        return Some(ViewerKind::Markdown);
    }
    // Delimited text has no magic bytes: classification is extension-only,
    // and misnamed content keeps the extension's own classification.
    if matches!(
        spreadsheet_format_from_extension(path),
        Some("CSV") | Some("TSV")
    ) {
        return Some(ViewerKind::Sheet);
    }
    let ext_kind = if is_pdf_extension(path) {
        Some(ViewerKind::Pdf)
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
        Some(ty) if is_audio_mime(ty.mime_type()) => Some(ViewerKind::Audio),
        Some(ty) if is_doc_mime(ty.mime_type()) => Some(ViewerKind::Doc),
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
        None => ext_kind,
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
    let kind = detect_kind_from_bytes(path, head.as_deref());
    let package = matches!(kind, Some(ViewerKind::Doc | ViewerKind::Sheet))
        && !matches!(spreadsheet_format_from_extension(path), Some("CSV" | "TSV"));
    if !package
        && head
            .as_deref()
            .is_some_and(|b| crate::pager::is_container(b) || b.starts_with(b"bplist00"))
    {
        return FileRoute::Paged;
    }
    if kind.is_none() && detect_video_format_from_bytes(path, head.as_deref()).is_some() {
        return FileRoute::Paged;
    }
    kind.map_or(FileRoute::Editor, FileRoute::Viewer)
}

pub fn detect_kind(path: &Path) -> Option<ViewerKind> {
    let head = read_magic_head(path).ok()?;
    detect_kind_from_bytes(path, head.as_deref())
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
        m if m.starts_with("image/") => "Image",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "DOCX",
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
    sniff_kind_label_from_bytes(&buf)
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
    // Minimal ISO-BMFF ftyp box for HEIC (`ftypheic`).
    const HEIC_HEAD: &[u8] = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00heicmif1";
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

        // HEIC and PDF map to None even if misnamed .jpg/.png.
        assert_eq!(
            detect_image_format_from_bytes(Path::new("photo.heic"), Some(HEIC_HEAD)),
            None
        );
        assert_eq!(
            detect_image_format_from_bytes(Path::new("fake.jpg"), Some(HEIC_HEAD)),
            None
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
        assert_eq!(detect_kind(&heic_as_pdf), None);

        let heic = dir.join("iphone.heic");
        std::fs::write(&heic, HEIC_HEAD).unwrap();
        assert_eq!(detect_kind(&heic), None);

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
    fn fit_page_scale_fits_whole_page_and_never_upscales() {
        // Exact fit at 100% when page equals viewport.
        assert!((ZoomState::fit_page_scale(612.0, 792.0, 612.0, 792.0) - 1.0).abs() < 1e-9);
        // Width-constrained: 1224-wide page in a 612-wide viewport.
        assert!((ZoomState::fit_page_scale(1224.0, 792.0, 612.0, 1000.0) - 0.5).abs() < 1e-9);
        // Height-constrained: 1584-tall page in a 792-tall viewport.
        assert!((ZoomState::fit_page_scale(612.0, 1584.0, 1000.0, 792.0) - 0.5).abs() < 1e-9);
        // Small page in a large viewport never upscales past 100%.
        assert_eq!(ZoomState::fit_page_scale(612.0, 792.0, 5000.0, 6000.0), 1.0);
        // Degenerate inputs fall back to 1.0.
        assert_eq!(ZoomState::fit_page_scale(0.0, 792.0, 500.0, 600.0), 1.0);
        assert_eq!(ZoomState::fit_page_scale(612.0, 792.0, -1.0, 600.0), 1.0);
        assert_eq!(
            ZoomState::fit_page_scale(612.0, f64::NAN, 500.0, 600.0),
            1.0
        );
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
            }
        );
        assert!(legacy_pdf.is_valid());

        // A Fit Page MediaState::Pdf survives a save/load round-trip.
        let fit_pdf = MediaState::Pdf {
            zoom: fit_page,
            page: 3,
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
                zoom: ZoomState::default()
            }
        );

        let minimal: MediaState = serde_json::from_str(r#"{"kind":"doc"}"#).unwrap();
        assert_eq!(minimal, default_doc);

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
            (HEIC_HEAD, "Image"),
            (&xlsx, "XLSX"),
            (&docx, "DOCX"),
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
        let mp4 = dir.join("movie.mp4");
        std::fs::write(&mp4, MP4_HEAD).unwrap();
        assert_eq!(file_route(&mp4), FileRoute::Paged);
        let corrupt = dir.join("broken.webm");
        std::fs::write(&corrupt, b"not-ebml").unwrap();
        assert_eq!(file_route(&corrupt), FileRoute::Paged);
        let png_as_mp4 = dir.join("fake.mp4");
        std::fs::write(&png_as_mp4, PNG_HEAD).unwrap();
        assert_eq!(
            file_route(&png_as_mp4),
            FileRoute::Viewer(ViewerKind::Image)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
