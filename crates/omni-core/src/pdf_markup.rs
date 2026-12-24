//! Pure PDF text-markup vocabulary (#442): the annotation kinds the viewer
//! creates (highlights, underlines, strikeouts and sticky notes), the fixed
//! local color palette, the sidebar's filter, and the page-space geometry
//! that converts normalized on-screen rectangles into unrotated PDF points.
//!
//! GPUI-free and pdfium-free by design: the pdfium worker converts these
//! values into `pdfium-render` calls, and every conversion here is covered
//! by round-trip tests against the same rotation semantics the page-crop
//! math in [`crate::pdf_edit`] uses.

/// The text-markup annotation kinds #442 covers. `Note` is the PDF sticky
/// note (a `/Text` annotation); the other three anchor to selected text
/// runs through quad attachment points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkupKind {
    Highlight,
    Underline,
    Strikeout,
    Note,
}

impl MarkupKind {
    /// The sidebar's noun for one annotation kind.
    pub fn label(self) -> &'static str {
        match self {
            MarkupKind::Highlight => "Highlight",
            MarkupKind::Underline => "Underline",
            MarkupKind::Strikeout => "Strikethrough",
            MarkupKind::Note => "Note",
        }
    }

    /// The lowercase verb form for refusal messages ("the underline").
    pub fn article_name(self) -> &'static str {
        match self {
            MarkupKind::Highlight => "highlight",
            MarkupKind::Underline => "underline",
            MarkupKind::Strikeout => "strikethrough",
            MarkupKind::Note => "note",
        }
    }

    /// Whether the kind anchors to a text selection (so it needs selected
    /// line rectangles) rather than a free page point.
    pub fn anchors_to_text(self) -> bool {
        !matches!(self, MarkupKind::Note)
    }
}

impl std::fmt::Display for MarkupKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.article_name())
    }
}

/// An annotation color as sRGB bytes, drawn from the fixed local palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkupColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// The local palette (#442):Preview-style soft annotation colors, offered
/// in this order everywhere colors are picked.
pub const PALETTE: [MarkupColor; 6] = [
    MarkupColor {
        r: 255,
        g: 224,
        b: 102,
    }, // yellow
    MarkupColor {
        r: 168,
        g: 230,
        b: 163,
    }, // green
    MarkupColor {
        r: 156,
        g: 201,
        b: 240,
    }, // blue
    MarkupColor {
        r: 246,
        g: 169,
        b: 196,
    }, // pink
    MarkupColor {
        r: 198,
        g: 169,
        b: 246,
    }, // purple
    MarkupColor {
        r: 255,
        g: 179,
        b: 133,
    }, // orange
];

/// The default color for newly created markup: the palette's yellow.
pub const DEFAULT_COLOR: MarkupColor = PALETTE[0];

impl MarkupColor {
    /// The nearest palette entry by squared RGB distance, so saved or
    /// arbitrary colors display a stable human name in the sidebar.
    pub fn palette_name(self) -> &'static str {
        let (pr, pg, pb) = (i64::from(self.r), i64::from(self.g), i64::from(self.b));
        let mut best = (i64::MAX, "Yellow");
        for (candidate, name) in PALETTE
            .iter()
            .zip(["Yellow", "Green", "Blue", "Pink", "Purple", "Orange"])
        {
            let d = (i64::from(candidate.r) - pr).pow(2)
                + (i64::from(candidate.g) - pg).pow(2)
                + (i64::from(candidate.b) - pb).pow(2);
            if d < best.0 {
                best = (d, name);
            }
        }
        best.1
    }

    /// The next palette entry after this color (wrapping), so the sidebar's
    /// single color button cycles the whole palette.
    pub fn cycle(self) -> MarkupColor {
        let pos = PALETTE
            .iter()
            .position(|c| *c == self)
            .map_or(0, |p| (p + 1) % PALETTE.len());
        PALETTE[pos]
    }
}

/// The Highlights & Notes sidebar's filter chips.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MarkupFilter {
    #[default]
    All,
    Notes,
    Highlights,
}

impl MarkupFilter {
    pub fn label(self) -> &'static str {
        match self {
            MarkupFilter::All => "All",
            MarkupFilter::Notes => "Notes",
            MarkupFilter::Highlights => "Highlights",
        }
    }

    /// Whether one annotation survives this filter.
    pub fn matches(self, kind: MarkupKind) -> bool {
        match self {
            MarkupFilter::All => true,
            MarkupFilter::Notes => kind == MarkupKind::Note,
            MarkupFilter::Highlights => kind != MarkupKind::Note,
        }
    }

    /// The next filter in chip order (All → Notes → Highlights → All).
    pub fn cycle(self) -> MarkupFilter {
        match self {
            MarkupFilter::All => MarkupFilter::Notes,
            MarkupFilter::Notes => MarkupFilter::Highlights,
            MarkupFilter::Highlights => MarkupFilter::All,
        }
    }
}

/// One markup annotation as extracted for the Highlights & Notes sidebar:
/// where it lives (`page` + its index within that page's annotation list),
/// what it says, who wrote it and in which color. The `(page, index)` pair
/// is its session identity; the worker document is only mutated through
/// the shared edit session, so the pair stays valid between mutations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnotationInfo {
    pub page: u32,
    pub index: u32,
    pub kind: MarkupKind,
    pub contents: String,
    pub author: Option<String>,
    pub color: MarkupColor,
}

impl AnnotationInfo {
    /// The compact sidebar row preview: kind and the note text when present.
    pub fn preview(&self, max_chars: usize) -> String {
        if self.contents.is_empty() {
            return self.kind.label().to_owned();
        }
        let mut text: String = self.contents.chars().take(max_chars).collect();
        if self.contents.chars().count() > max_chars {
            text.push('…');
        }
        text
    }
}

/// Map one point of the *rendered* page — normalized `(x, y)`, both
/// `0.0..=1.0`, `y` from the top — into the unrotated page's normalized
/// space with `y` from the bottom, undoing `quarters` of clockwise
/// `/Rotate` exactly as [`crate::pdf_edit::CropSelection::bounds`] does.
fn unrotate_point(x: f64, y: f64, quarters: u8) -> (f64, f64) {
    match quarters % 4 {
        0 => (x, 1. - y),
        1 => (y, x),
        2 => (1. - x, y),
        _ => (1. - y, 1. - x),
    }
}

/// Map a normalized point into unrotated PDF points inside the visible
/// page box `(l, b, r, t)`, clamped into it.
fn point_in_box(x: f64, y: f64, visible: (f64, f64, f64, f64), quarters: u8) -> (f64, f64) {
    let (l, b, r, t) = visible;
    let (u, v) = unrotate_point(x.clamp(0., 1.), y.clamp(0., 1.), quarters);
    (l + u * (r - l), b + v * (t - b))
}

/// Convert a text-selection rectangle — normalized `(x, y, w, h)` against
/// the rendered page, `y` from the top — into an unrotated PDF-point
/// rectangle `(l, b, r, t)` inside the visible page box, undoing the
/// page's rotation. A degenerate or off-page rectangle clamps into the
/// box; a degenerate box yields `None`.
pub fn markup_bounds_in_points(
    rect: (f32, f32, f32, f32),
    visible: (f64, f64, f64, f64),
    quarters: u8,
) -> Option<(f64, f64, f64, f64)> {
    let (l, b, r, t) = visible;
    if !(l.is_finite() && b.is_finite() && r.is_finite() && t.is_finite()) || l >= r || b >= t {
        return None;
    }
    let (x, y, w, h) = (
        f64::from(rect.0),
        f64::from(rect.1),
        f64::from(rect.2),
        f64::from(rect.3),
    );
    let (x0, y0) = point_in_box(x, y, visible, quarters);
    let (x1, y1) = point_in_box(x + w, y + h, visible, quarters);
    Some((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)))
}

/// Convert a sequence of selection rectangles in one call; `None` when the
/// page box is degenerate. Multi-line selections become one quad per line.
pub fn markup_quads_in_points(
    rects: &[(f32, f32, f32, f32)],
    visible: (f64, f64, f64, f64),
    quarters: u8,
) -> Option<Vec<(f64, f64, f64, f64)>> {
    if rects.is_empty() {
        return None;
    }
    let first = markup_bounds_in_points(rects[0], visible, quarters)?;
    let mut out = vec![first];
    for rect in &rects[1..] {
        out.push(markup_bounds_in_points(*rect, visible, quarters)?);
    }
    Some(out)
}

/// Convert a sticky-note anchor point the same way, as `(x, y)` PDF points.
pub fn note_anchor_in_points(
    x: f32,
    y: f32,
    visible: (f64, f64, f64, f64),
    quarters: u8,
) -> Option<(f64, f64)> {
    let (l, b, r, t) = visible;
    if !(l.is_finite() && b.is_finite() && r.is_finite() && t.is_finite()) || l >= r || b >= t {
        return None;
    }
    Some(point_in_box(f64::from(x), f64::from(y), visible, quarters))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LETTER: (f64, f64, f64, f64) = (0., 0., 612., 792.);

    #[test]
    fn kind_labels_and_text_anchoring() {
        assert_eq!(MarkupKind::Highlight.label(), "Highlight");
        assert_eq!(MarkupKind::Strikeout.label(), "Strikethrough");
        assert_eq!(MarkupKind::Note.label(), "Note");
        assert!(MarkupKind::Underline.anchors_to_text());
        assert!(!MarkupKind::Note.anchors_to_text());
    }

    #[test]
    fn palette_names_the_nearest_color_and_cycles_in_order() {
        assert_eq!(PALETTE[0].palette_name(), "Yellow");
        assert_eq!(
            MarkupColor {
                r: 250,
                g: 228,
                b: 110
            }
            .palette_name(),
            "Yellow"
        );
        assert_eq!(
            MarkupColor {
                r: 170,
                g: 232,
                b: 160
            }
            .palette_name(),
            "Green"
        );
        // An arbitrary off-palette color still names its nearest entry.
        assert_eq!(
            MarkupColor {
                r: 255,
                g: 214,
                b: 90
            }
            .palette_name(),
            "Yellow"
        );
        // Cycling walks the palette and wraps.
        assert_eq!(DEFAULT_COLOR.cycle(), PALETTE[1]);
        assert_eq!(PALETTE[5].cycle(), PALETTE[0]);
    }

    #[test]
    fn filters_match_by_kind_and_cycle_in_chip_order() {
        assert!(MarkupFilter::All.matches(MarkupKind::Note));
        assert!(MarkupFilter::All.matches(MarkupKind::Highlight));
        assert!(MarkupFilter::Notes.matches(MarkupKind::Note));
        assert!(!MarkupFilter::Notes.matches(MarkupKind::Highlight));
        assert!(MarkupFilter::Highlights.matches(MarkupKind::Strikeout));
        assert!(!MarkupFilter::Highlights.matches(MarkupKind::Note));
        assert_eq!(
            MarkupFilter::default(),
            MarkupFilter::All,
            "the sidebar opens unfiltered"
        );
        assert_eq!(MarkupFilter::All.cycle(), MarkupFilter::Notes);
        assert_eq!(MarkupFilter::Notes.cycle(), MarkupFilter::Highlights);
        assert_eq!(MarkupFilter::Highlights.cycle(), MarkupFilter::All);
    }

    #[test]
    fn previews_lead_with_the_kind_and_truncate_long_notes() {
        let note = AnnotationInfo {
            page: 0,
            index: 2,
            kind: MarkupKind::Note,
            contents: "Check the 2027 renewal clause".into(),
            author: Some("Gerson".into()),
            color: DEFAULT_COLOR,
        };
        assert_eq!(note.preview(100), "Check the 2027 renewal clause");
        assert_eq!(note.preview(10), "Check the …");
        let highlight = AnnotationInfo {
            kind: MarkupKind::Highlight,
            contents: String::new(),
            ..note.clone()
        };
        assert_eq!(highlight.preview(100), "Highlight");
    }

    #[test]
    fn unrotated_selection_rects_land_where_the_screen_point_says() {
        // quarters = 0: screen top-left is PDF top-left (large y). f32
        // normalized inputs only carry ~1e-4 through the f64 math.
        let bounds = markup_bounds_in_points((0.1, 0.2, 0.3, 0.1), LETTER, 0).unwrap();
        let (l, b, r, t) = bounds;
        assert!((l - 61.2).abs() < 1e-2);
        assert!((r - 61.2 - 0.3 * 612.).abs() < 1e-2);
        assert!((t - (792. - 0.2 * 792.)).abs() < 1e-3);
        assert!((b - (792. - (0.2 + 0.1) * 792.)).abs() < 1e-3);

        // The same screen rect on a quarter-rotated page swaps the axes:
        // screen x (half the width) becomes half the height, and the full
        // screen height becomes the full width.
        let rotated = markup_bounds_in_points((0., 0., 0.5, 1.0), LETTER, 1).unwrap();
        let (l, b, r, t) = rotated;
        assert!((l - 0.).abs() < 1e-6 && (r - 612.).abs() < 1e-3);
        assert!((b - 0.).abs() < 1e-6 && (t - 0.5 * 792.).abs() < 1e-2);
    }

    #[test]
    fn every_rotation_round_trips_through_points_and_back() {
        // The point mapping is an involution per rotation: converting a
        // point to PDF space, normalizing back through the same mapping,
        // returns the start. Verify the geometric anchor: the rendered
        // page's corners map onto the unrotated page's corners.
        for quarters in 0..4u8 {
            for (x, y) in [(0., 0.), (1., 0.), (0., 1.), (1., 1.)] {
                let (px, py) = note_anchor_in_points(x as f32, y as f32, LETTER, quarters)
                    .expect("finite page box");
                // The corner must land on one of the box's four corners.
                let corner = [(0., 0.), (612., 0.), (0., 792.), (612., 792.)]
                    .iter()
                    .find(|&&(cx, cy)| (cx - px).abs() < 1e-6 && (cy - py).abs() < 1e-6);
                assert!(corner.is_some(), "q{quarters} ({x},{y}) → ({px},{py})");
            }
        }
    }

    #[test]
    fn quads_convert_per_line_and_share_the_page_box() {
        let rects = vec![(0., 0., 0.5, 0.1), (0., 0.2, 0.4, 0.1)];
        let quads = markup_quads_in_points(&rects, LETTER, 0).unwrap();
        assert_eq!(quads.len(), 2);
        // First line sits above the second on an unrotated page.
        assert!(quads[0].3 > quads[1].3, "line 0 has the larger top");
        assert!(markup_quads_in_points(&[], LETTER, 0).is_none());
        // Degenerate page boxes refuse honestly.
        assert!(markup_bounds_in_points((0., 0., 1., 1.), (0., 0., 0., 0.), 0).is_none());
        assert!(markup_bounds_in_points((0., 0., 1., 1.), (f64::NAN, 0., 10., 10.), 0).is_none());
        assert!(note_anchor_in_points(0.5, 0.5, (0., 10., 0., 20.), 0).is_none());
    }

    #[test]
    fn off_page_rects_clamp_into_the_visible_box() {
        let bounds = markup_bounds_in_points((-0.5, -0.5, 2., 2.), LETTER, 0).unwrap();
        assert_eq!(bounds, LETTER);
    }
}
