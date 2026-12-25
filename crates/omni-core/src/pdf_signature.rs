//! Pure signature vocabulary (#444): what a saved signature is, how a
//! capture session builds one (draw-in-a-box ink or typed text), and how a
//! placement maps the signature's own normalized stroke space into an
//! unrotated PDF-point rectangle.
//!
//! GPUI-free and pdfium-free, like `pdf_markup`: the worker converts
//! placements into page-content objects (one stroked path per ink
//! signature, one text object per typed signature), and every conversion
//! here reuses the same rotation helpers the shapes go through.
//!
//! The capture model never stores absolute screen coordinates: ink strokes
//! live in the capture box's normalized space (`0.0..=1.0`, `y` from the
//! top), so the same signature places identically at any size.

use std::fmt;

/// One saved signature's unique identity: 16 hex chars from 8 random
/// bytes, so placements can reference the library without indices shifting.
pub type SignatureId = String;

/// The typed-signature font, drawn from PDFium's built-in (always
/// embeddable, never bundled) set. All are slanted styles so a typed name
/// reads as a signature rather than body text; the pane cycles this list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SignatureFont {
    TimesItalic,
    HelveticaOblique,
    CourierOblique,
}

pub const SIGNATURE_FONTS: [SignatureFont; 3] = [
    SignatureFont::TimesItalic,
    SignatureFont::HelveticaOblique,
    SignatureFont::CourierOblique,
];

impl Default for SignatureFont {
    fn default() -> Self {
        SIGNATURE_FONTS[0]
    }
}

impl SignatureFont {
    /// The picker's label.
    pub fn label(self) -> &'static str {
        match self {
            SignatureFont::TimesItalic => "Times Italic",
            SignatureFont::HelveticaOblique => "Helvetica Oblique",
            SignatureFont::CourierOblique => "Courier Oblique",
        }
    }

    /// The PDFium built-in token the worker loads the font with.
    pub fn pdfium_name(self) -> &'static str {
        match self {
            SignatureFont::TimesItalic => "Times-Italic",
            SignatureFont::HelveticaOblique => "Helvetica-Oblique",
            SignatureFont::CourierOblique => "Courier-Oblique",
        }
    }

    /// The next font in picker order (wrapping).
    pub fn cycle(self) -> SignatureFont {
        let pos = SIGNATURE_FONTS
            .iter()
            .position(|f| *f == self)
            .map_or(0, |p| (p + 1) % SIGNATURE_FONTS.len());
        SIGNATURE_FONTS[pos]
    }
}

impl fmt::Display for SignatureFont {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The longest typed signature text accepted, so a runaway paste cannot
/// bloat the store or the saved PDF.
pub const MAX_TYPED_CHARS: usize = 64;
/// The most strokes one ink signature may carry.
pub const MAX_SIGNATURE_STROKES: usize = 64;
/// The most points one stroke may carry.
pub const MAX_STROKE_POINTS: usize = 256;
/// The minimum normalized spacing between adjacent stroke points.
pub const MIN_STROKE_SPACING: f64 = 0.01;

/// What a saved signature contains.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SignatureContent {
    /// Hand-drawn strokes in the capture box's normalized space, plus the
    /// box's width/height ratio, so a placement can propose a box of the
    /// same proportions without distorting the signature.
    Ink {
        strokes: Vec<Vec<(f64, f64)>>,
        aspect: f64,
    },
    /// Typed text with its font. Placement sizes the text to fit its box.
    Typed { text: String, font: SignatureFont },
}

/// One reusable signature in the encrypted library.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SavedSignature {
    pub id: SignatureId,
    pub name: String,
    /// Unix-seconds creation stamp, for the manager list's ordering.
    pub created: i64,
    pub content: SignatureContent,
}

impl SavedSignature {
    /// A fresh signature with a random identity and the current timestamp.
    pub fn new(name: String, content: SignatureContent) -> Self {
        let mut bytes = [0u8; 8];
        // Entropy failure cannot produce a colliding id from a fixed
        // fallback without opening a real risk, but the store must never
        // panic: fall back to a timestamp-derived id.
        let raw = getrandom::fill(&mut bytes)
            .map(|()| u64::from_le_bytes(bytes))
            .unwrap_or_else(|_| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0)
            });
        Self {
            id: format!("{raw:016x}"),
            name,
            created: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
            content,
        }
    }

    /// The manager list's noun: "Drawn" or the typed text's preview.
    pub fn preview(&self, max_chars: usize) -> String {
        match &self.content {
            SignatureContent::Ink { .. } => "Drawn signature".to_owned(),
            SignatureContent::Typed { text, .. } => {
                let mut out: String = text.chars().take(max_chars).collect();
                if text.chars().count() > max_chars {
                    out.push('…');
                }
                out
            }
        }
    }
}

/// Where a saved signature sits on a page: which library entry, and its
/// normalized page-space rectangle (`0.0..=1.0`, `y` from the top) — the
/// same space the canvas shapes use, so every screen mapping and rotation
/// conversion is shared.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SignaturePlacement {
    pub signature_id: SignatureId,
    /// Normalized `(x, y, w, h)` against the rendered page, `y` from the
    /// top. Always finite and in-page; construction clamps.
    pub rect: (f64, f64, f64, f64),
}

// Coordinates are clamped at every entry point, so the derived `PartialEq`
// never compares NaNs.
impl Eq for SignaturePlacement {}

/// The smallest normalized extent a placement accepts; smaller is a
/// mis-click, not a signature box.
pub const MIN_PLACEMENT_EXTENT: f64 = 0.02;
/// The most placed signatures one page may carry, mirroring
/// `MAX_SHAPES_PER_PAGE`.
pub const MAX_SIGNATURES_PER_PAGE: usize = 64;

impl SignaturePlacement {
    /// A placement from a raw rect; clamps the origin into the page and
    /// keeps width/height finite and positive. `None` for non-finite
    /// input or a degenerate (sub-minimum) box.
    pub fn new(signature_id: SignatureId, rect: (f64, f64, f64, f64)) -> Option<Self> {
        let (x, y, w, h) = rect;
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            return None;
        }
        let (w, h) = (w.clamp(0., 1.), h.clamp(0., 1.));
        if w < MIN_PLACEMENT_EXTENT || h < MIN_PLACEMENT_EXTENT {
            return None;
        }
        Some(Self {
            signature_id,
            rect: (
                x.clamp(0., (1. - w).max(0.)),
                y.clamp(0., (1. - h).max(0.)),
                w,
                h,
            ),
        })
    }

    /// The placement translated by `(dx, dy)`, clamped so its rect stays
    /// inside the page.
    pub fn moved(&self, dx: f64, dy: f64) -> Self {
        let (x, y, w, h) = self.rect;
        let nx = (x + dx).clamp(0., (1. - w).max(0.));
        let ny = (y + dy).clamp(0., (1. - h).max(0.));
        Self {
            rect: (nx, ny, w, h),
            ..self.clone()
        }
    }

    /// Resize by dragging the rect's bounds corner `handle` (`0` top-left
    /// … `3` bottom-right, same numbering as shapes); the opposite corner
    /// stays fixed. Returns `None` when the drag collapses below the
    /// minimum extent, which the caller surfaces as "keep the old rect".
    pub fn resized(&self, handle: usize, to: (f64, f64)) -> Option<Self> {
        if !(to.0.is_finite() && to.1.is_finite()) {
            return None;
        }
        let (x, y, w, h) = self.rect;
        let fixed = (
            if handle == 0 || handle == 2 { x + w } else { x },
            if handle == 0 || handle == 1 { y + h } else { y },
        );
        let (x0, y0) = (to.0.min(fixed.0), to.1.min(fixed.1));
        let (x1, y1) = (to.0.max(fixed.0), to.1.max(fixed.1));
        Self::new(self.signature_id.clone(), (x0, y0, x1 - x0, y1 - y0))
    }

    /// Whether a press at `point` (normalized) lands inside the rect,
    /// within `tolerance`.
    pub fn hit(&self, point: (f64, f64), tolerance: f64) -> bool {
        let (x, y, w, h) = self.rect;
        point.0 >= x - tolerance
            && point.0 <= x + w + tolerance
            && point.1 >= y - tolerance
            && point.1 <= y + h + tolerance
    }
}

/// The capture session behind the draw-in-a-box canvas (#444). Feeds
/// pointer points in the capture box's normalized space (`0.0..=1.0`, `y`
/// from the top) and hands back a finished [`SignatureContent`]. GPUI-free;
/// the viewer's capture panel drives it.
#[derive(Clone, Debug, Default)]
pub struct SignatureCapture {
    strokes: Vec<Vec<(f64, f64)>>,
    current: Vec<(f64, f64)>,
    drawing: bool,
}

impl SignatureCapture {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every committed stroke, for the live preview.
    pub fn strokes(&self) -> &[Vec<(f64, f64)>] {
        &self.strokes
    }

    /// The in-progress stroke, for the live preview.
    pub fn current(&self) -> Option<&[(f64, f64)]> {
        if self.drawing {
            Some(&self.current)
        } else {
            None
        }
    }

    fn clamp_point(point: (f64, f64)) -> Option<(f64, f64)> {
        (point.0.is_finite() && point.1.is_finite())
            .then(|| (point.0.clamp(0., 1.), point.1.clamp(0., 1.)))
    }

    /// A press starts a stroke (or extends the current one).
    pub fn press(&mut self, point: (f64, f64)) {
        let Some(p) = Self::clamp_point(point) else {
            return;
        };
        self.drawing = true;
        self.current = vec![p];
    }

    /// A drag extends the current stroke; points closer than
    /// [`MIN_STROKE_SPACING`] collapse and the list caps at
    /// [`MAX_STROKE_POINTS`].
    pub fn drag(&mut self, point: (f64, f64)) {
        if !self.drawing {
            return;
        }
        let Some(p) = Self::clamp_point(point) else {
            return;
        };
        let spaced = self
            .current
            .last()
            .is_none_or(|last| (p.0 - last.0).hypot(p.1 - last.1) >= MIN_STROKE_SPACING);
        if spaced && self.current.len() < MAX_STROKE_POINTS {
            self.current.push(p);
        }
    }

    /// Release commits the in-progress stroke. Single-point strokes are
    /// dots — kept only if they are deliberate (a press with no drag
    /// becomes a dot stroke).
    pub fn end_stroke(&mut self) {
        if !self.drawing {
            return;
        }
        self.drawing = false;
        if self.current.is_empty() || self.strokes.len() >= MAX_SIGNATURE_STROKES {
            self.current.clear();
            return;
        }
        self.strokes.push(std::mem::take(&mut self.current));
    }

    /// Clear the box (the panel's Clear button).
    pub fn clear(&mut self) {
        self.strokes.clear();
        self.current.clear();
        self.drawing = false;
    }

    /// Whether anything drawn survives a save.
    pub fn has_ink(&self) -> bool {
        self.strokes.iter().any(|s| !s.is_empty())
    }

    /// Finish the capture into a storable [`SignatureContent::Ink`].
    /// `None` when the box is empty. The strokes are re-normalized to the
    /// tight ink bounds (with a small margin) and the box's aspect ratio
    /// recorded, so the saved signature carries no dead margin.
    pub fn finish_ink(&self) -> Option<SignatureContent> {
        if !self.has_ink() {
            return None;
        }
        let points = self.strokes.iter().flatten().copied().collect::<Vec<_>>();
        let (min_x, max_x, min_y, max_y) = points.iter().fold(
            (
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
            ),
            |acc, &(x, y)| (acc.0.min(x), acc.1.max(x), acc.2.min(y), acc.3.max(y)),
        );
        const MARGIN: f64 = 0.02;
        let span_x = (max_x - min_x + 2. * MARGIN).max(2. * MARGIN);
        let span_y = (max_y - min_y + 2. * MARGIN).max(2. * MARGIN);
        let normalize =
            |(x, y): (f64, f64)| ((x - min_x + MARGIN) / span_x, (y - min_y + MARGIN) / span_y);
        let strokes = self
            .strokes
            .iter()
            .map(|stroke| stroke.iter().map(|&p| normalize(p)).collect())
            .collect();
        Some(SignatureContent::Ink {
            strokes,
            aspect: span_x / span_y,
        })
    }

    /// Finish a typed capture. `None` for empty or over-length text.
    pub fn finish_typed(text: &str, font: SignatureFont) -> Option<SignatureContent> {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_TYPED_CHARS {
            return None;
        }
        Some(SignatureContent::Typed {
            text: trimmed.to_owned(),
            font,
        })
    }
}

/// The centered default placement rect for a signature on any page: ink
/// placements propose a box matching the capture aspect (a third of the
/// page wide); typed placements get a low, wide box.
pub fn default_placement_rect(content: &SignatureContent) -> (f64, f64, f64, f64) {
    match content {
        SignatureContent::Ink { aspect, .. } => {
            let aspect = aspect.clamp(0.25, 8.0);
            let w = 0.35_f64;
            let h = (w / aspect).clamp(0.06, 0.6);
            (0.5 - w / 2., 0.45 - h / 2., w, h)
        }
        SignatureContent::Typed { .. } => (0.3, 0.42, 0.4, 0.1),
    }
}

/// One signature's strokes in unrotated PDF points, ready for the worker
/// to bake as exactly one stroked path object. The placement's normalized
/// page rect maps through the same rotation-aware conversion the shapes
/// use; the stroke space maps linearly into that rect (`y` flipped, since
/// stroke space runs from the top).
pub fn signature_strokes_in_points(
    content: &SignatureContent,
    rect_points: (f64, f64, f64, f64),
) -> Option<Vec<Vec<(f64, f64)>>> {
    let (l, b, r, t) = rect_points;
    if !(l.is_finite() && b.is_finite() && r.is_finite() && t.is_finite()) || l >= r || b >= t {
        return None;
    }
    match content {
        SignatureContent::Ink { strokes, .. } => Some(
            strokes
                .iter()
                .map(|stroke| {
                    stroke
                        .iter()
                        .map(|&(sx, sy)| (l + sx * (r - l), b + (1. - sy) * (t - b)))
                        .collect()
                })
                .collect(),
        ),
        SignatureContent::Typed { .. } => None,
    }
}

/// A typed signature's target rectangle in unrotated PDF points, for the
/// worker to size and place its text object into.
pub fn typed_rect_in_points(
    content: &SignatureContent,
    rect_points: (f64, f64, f64, f64),
) -> Option<(&'static str, String, (f64, f64, f64, f64))> {
    let (l, b, r, t) = rect_points;
    if !(l.is_finite() && b.is_finite() && r.is_finite() && t.is_finite()) || l >= r || b >= t {
        return None;
    }
    match content {
        SignatureContent::Ink { .. } => None,
        SignatureContent::Typed { text, font } => {
            Some((font.pdfium_name(), text.clone(), (l, b, r, t)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts_cycle_and_name_the_pdfium_built_ins() {
        assert_eq!(SignatureFont::default(), SignatureFont::TimesItalic);
        assert_eq!(SignatureFont::TimesItalic.label(), "Times Italic");
        assert_eq!(
            SignatureFont::HelveticaOblique.pdfium_name(),
            "Helvetica-Oblique"
        );
        assert_eq!(
            SignatureFont::CourierOblique.cycle(),
            SignatureFont::TimesItalic,
            "the picker wraps"
        );
        assert_eq!(SignatureFont::default().cycle(), SIGNATURE_FONTS[1]);
    }

    #[test]
    fn capture_accumulates_spaced_bounded_strokes() {
        let mut cap = SignatureCapture::new();
        assert!(!cap.has_ink());
        assert!(cap.current().is_none(), "nothing draws before a press");
        cap.press((0.1, 0.5));
        assert!(cap.current().is_some());
        // A dense input still yields one point per minimum spacing.
        for i in 1..=(MAX_STROKE_POINTS + 100) {
            cap.drag((0.1 + MIN_STROKE_SPACING * i as f64 * 0.5, 0.5));
        }
        assert!(cap.current().unwrap().len() <= MAX_STROKE_POINTS);
        cap.end_stroke();
        // Off-box and non-finite points clamp or drop out.
        cap.press((2.0, -1.0));
        assert_eq!(cap.current().unwrap(), &[(1.0, 0.0)]);
        cap.drag((f64::NAN, 0.5));
        assert_eq!(cap.current().unwrap().len(), 1);
        // A drag without a press never draws.
        let mut idle = SignatureCapture::new();
        idle.drag((0.5, 0.5));
        assert!(idle.current().is_none());
        idle.end_stroke();
        assert!(!idle.has_ink());
    }

    #[test]
    fn capture_finishes_normalized_ink_with_aspect() {
        let mut cap = SignatureCapture::new();
        assert!(
            cap.finish_ink().is_none(),
            "an empty box is not a signature"
        );
        cap.press((0.2, 0.6));
        cap.drag((0.6, 0.2));
        cap.end_stroke();
        let Some(SignatureContent::Ink { strokes, aspect }) = cap.finish_ink() else {
            panic!("ink content expected");
        };
        assert_eq!(strokes.len(), 1);
        let stroke = &strokes[0];
        // Re-normalized to the ink bounds plus margin: every point lands
        // strictly inside 0..1 on both axes.
        for &(x, y) in stroke.iter() {
            assert!((0.0..=1.0).contains(&x), "x {x} in range");
            assert!((0.0..=1.0).contains(&y), "y {y} in range");
        }
        // The first point sits at the margin corner; the aspect reflects
        // the drawn span (0.4 wide, 0.4 tall → 1.0).
        assert!((aspect - 1.0).abs() < 1e-9);
        // A flat wide stroke yields a wide aspect.
        let mut wide = SignatureCapture::new();
        wide.press((0.0, 0.5));
        wide.drag((0.9, 0.5));
        wide.end_stroke();
        let Some(SignatureContent::Ink { aspect, .. }) = wide.finish_ink() else {
            panic!("ink content expected");
        };
        assert!(aspect > 3.0, "a wide stroke has a wide aspect: {aspect}");
    }

    #[test]
    fn capture_bounds_strokes_and_clear_works() {
        let mut cap = SignatureCapture::new();
        // A press with no drag is a deliberate dot: one one-point stroke.
        cap.press((0.1, 0.1));
        cap.end_stroke();
        assert!(cap.has_ink(), "a deliberate dot is ink");
        for _ in 0..MAX_SIGNATURE_STROKES {
            cap.press((0.1, 0.1));
            cap.end_stroke();
        }
        assert_eq!(cap.strokes().len(), MAX_SIGNATURE_STROKES, "the cap holds");
        // A further stroke is refused once the cap is reached.
        cap.press((0.2, 0.2));
        cap.drag((0.3, 0.3));
        cap.end_stroke();
        assert_eq!(cap.strokes().len(), MAX_SIGNATURE_STROKES);
        cap.clear();
        assert!(cap.strokes().is_empty() && !cap.has_ink());
    }

    #[test]
    fn typed_capture_trims_validates_and_caps() {
        assert!(SignatureCapture::finish_typed("   ", SignatureFont::default()).is_none());
        let long = "x".repeat(MAX_TYPED_CHARS + 1);
        assert!(SignatureCapture::finish_typed(&long, SignatureFont::default()).is_none());
        let Some(SignatureContent::Typed { text, font }) =
            SignatureCapture::finish_typed("  Gerson  ", SignatureFont::CourierOblique)
        else {
            panic!("typed content expected");
        };
        assert_eq!(text, "Gerson");
        assert_eq!(font, SignatureFont::CourierOblique);
    }

    #[test]
    fn placements_clamp_reject_and_move_inside_the_page() {
        assert!(SignaturePlacement::new("a".into(), (0.1, 0.1, f64::NAN, 0.1)).is_none());
        assert!(
            SignaturePlacement::new("a".into(), (0.1, 0.1, MIN_PLACEMENT_EXTENT / 2., 0.1))
                .is_none(),
            "a click is not a placement"
        );
        let p = SignaturePlacement::new("a".into(), (0.8, 0.8, 0.4, 0.4)).unwrap();
        // An origin past the edge clamps so the rect stays inside.
        assert_eq!(p.rect, (0.6, 0.6, 0.4, 0.4));
        let moved = p.moved(-2.0, 0.0);
        assert_eq!(moved.rect, (0.0, 0.6, 0.4, 0.4));
        assert!(moved.hit((0.2, 0.8), 0.01));
        assert!(!moved.hit((0.5, 0.1), 0.01));
    }

    #[test]
    fn resizing_moves_one_corner_and_refuses_collapse() {
        let p = SignaturePlacement::new("a".into(), (0.1, 0.2, 0.3, 0.3)).unwrap();
        // Handle 0 (top-left) dragged keeps the bottom-right fixed.
        let r = p.resized(0, (0.0, 0.0)).unwrap();
        assert_eq!(r.rect, (0.0, 0.0, 0.4, 0.5));
        // Handle 3 (bottom-right) dragged keeps the top-left fixed.
        let r = p.resized(3, (0.9, 0.9)).unwrap();
        assert_eq!(r.rect, (0.1, 0.2, 0.8, 0.7));
        // A drag that collapses below the minimum extent is refused.
        assert!(p.resized(3, (0.12, 0.22)).is_none());
        assert!(p.resized(1, (f64::NAN, 0.5)).is_none());
    }

    #[test]
    fn strokes_map_into_the_target_rect_with_the_y_flip() {
        let content = SignatureContent::Ink {
            strokes: vec![vec![(0.0, 0.0), (1.0, 1.0)]],
            aspect: 1.0,
        };
        let rect = (100.0, 100.0, 200.0, 200.0);
        let paths = signature_strokes_in_points(&content, rect).unwrap();
        assert_eq!(paths, vec![vec![(100.0, 200.0), (200.0, 100.0)]]);
        // Typed content has no stroke paths.
        let typed = SignatureContent::Typed {
            text: "x".into(),
            font: SignatureFont::default(),
        };
        assert!(signature_strokes_in_points(&typed, rect).is_none());
        // Degenerate target rects refuse honestly.
        assert!(signature_strokes_in_points(&content, (0., 0., 0., 0.)).is_none());
        assert!(signature_strokes_in_points(&content, (0., 0., f64::NAN, 1.)).is_none());
        // Ink content has no typed rect.
        assert!(typed_rect_in_points(&content, rect).is_none());
        let (font, text, typed_rect) = typed_rect_in_points(&typed, rect).unwrap();
        assert_eq!(font, "Times-Italic");
        assert_eq!(text, "x");
        assert_eq!(typed_rect, rect);
        assert!(typed_rect_in_points(&typed, (f64::NAN, 0., 1., 1.)).is_none());
    }

    #[test]
    fn ids_are_unique_and_previews_read() {
        let ink = ink_fixture("Initials");
        let typed = SavedSignature::new(
            "Full name".into(),
            SignatureContent::Typed {
                text: "Gerson Nazareth".into(),
                font: SignatureFont::default(),
            },
        );
        assert_ne!(ink.id, typed.id, "random ids never collide in practice");
        assert!(!ink.id.is_empty());
        assert_eq!(ink.preview(100), "Drawn signature");
        assert_eq!(typed.preview(100), "Gerson Nazareth");
        assert_eq!(typed.preview(6), "Gerson…");
    }

    fn ink_fixture(name: &str) -> SavedSignature {
        SavedSignature::new(
            name.to_owned(),
            SignatureContent::Ink {
                strokes: vec![vec![(0.1, 0.5), (0.5, 0.1)]],
                aspect: 1.5,
            },
        )
    }
}
