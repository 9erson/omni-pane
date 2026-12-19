use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read, path::Path};

pub const MIN_ZOOM: f64 = 0.1;
pub const MAX_ZOOM: f64 = 8.0;
pub const ZOOM_STEP: f64 = 1.25;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViewerKind {
    Image,
    Pdf,
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoomState {
    /// `None` means shrink-to-fit (never upscaling past 100%).
    /// `Some(scale)` means an explicit zoom factor clamped to `MIN_ZOOM..=MAX_ZOOM`.
    pub scale: Option<f64>,
    pub pan_x: f64,
    pub pan_y: f64,
}

impl Default for ZoomState {
    fn default() -> Self {
        Self {
            scale: None,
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
        let margin_x = view_w.min(dw).min(48.0);
        let margin_y = view_h.min(dh).min(48.0);
        let max_x = ((dw + view_w) * 0.5 - margin_x).max(0.0);
        let max_y = ((dh + view_h) * 0.5 - margin_y).max(0.0);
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
}

impl Default for MediaState {
    fn default() -> Self {
        Self::Image {
            zoom: ZoomState::default(),
        }
    }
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
        }
    }

    pub fn kind(&self) -> ViewerKind {
        match self {
            Self::Image { .. } => ViewerKind::Image,
            Self::Pdf { .. } => ViewerKind::Pdf,
        }
    }

    pub fn is_valid(&self) -> bool {
        match self {
            Self::Image { zoom } | Self::Pdf { zoom, .. } => zoom.is_valid(),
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

/// Classify a v1 image format using extension first, then `infer` magic-byte
/// sniffing as the deciding/correcting step.
pub fn detect_image_format_from_bytes(path: &Path, head: Option<&[u8]>) -> Option<&'static str> {
    let ext_format = format_from_extension(path);
    let Some(buf) = head else {
        return ext_format;
    };
    match infer::get(buf) {
        Some(ty) => match ty.mime_type() {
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
        },
        None => ext_format,
    }
}

fn is_pdf_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

fn read_magic_head(path: &Path) -> Result<Option<Vec<u8>>, ()> {
    let meta = std::fs::metadata(path).ok();
    if meta.as_ref().is_some_and(|m| m.is_dir()) {
        return Err(());
    }
    if meta.as_ref().is_some_and(|m| m.is_file()) {
        let mut file = File::open(path).map_err(|_| ())?;
        let mut buf = Vec::with_capacity(512);
        let _ = (&mut file).take(512).read_to_end(&mut buf);
        Ok(Some(buf))
    } else {
        Ok(None)
    }
}

pub fn detect_image_format(path: &Path) -> Option<&'static str> {
    let head = read_magic_head(path).ok()?;
    detect_image_format_from_bytes(path, head.as_deref())
}

/// Classify a viewer kind (image vs PDF) using `infer` magic-byte sniffing first
/// so content overrides misnamed extensions, falling back to extension when bytes
/// are unavailable or unrecognized (so corrupt/missing files open their error card).
pub fn detect_kind_from_bytes(path: &Path, head: Option<&[u8]>) -> Option<ViewerKind> {
    let ext_kind = if is_pdf_extension(path) {
        Some(ViewerKind::Pdf)
    } else if format_from_extension(path).is_some() {
        Some(ViewerKind::Image)
    } else {
        None
    };
    let Some(buf) = head else {
        return ext_kind;
    };
    match infer::get(buf) {
        Some(ty) if ty.mime_type() == "application/pdf" => Some(ViewerKind::Pdf),
        Some(_) => detect_image_format_from_bytes(path, Some(buf)).map(|_| ViewerKind::Image),
        None => ext_kind,
    }
}

pub fn detect_kind(path: &Path) -> Option<ViewerKind> {
    let head = read_magic_head(path).ok()?;
    detect_kind_from_bytes(path, head.as_deref())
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
        assert_eq!(detect_kind(&PathBuf::from("/nonexistent/notes.md")), None);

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
}
