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
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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

/// The Highlights & Notes sidebar's filter chips. `Shapes` shows the
/// canvas drawing tools' output (#443), which lives in the session model
/// rather than the worker's annotation list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MarkupFilter {
    #[default]
    All,
    Notes,
    Highlights,
    Shapes,
}

impl MarkupFilter {
    pub fn label(self) -> &'static str {
        match self {
            MarkupFilter::All => "All",
            MarkupFilter::Notes => "Notes",
            MarkupFilter::Highlights => "Highlights",
            MarkupFilter::Shapes => "Shapes",
        }
    }

    /// Whether one annotation survives this filter.
    pub fn matches(self, kind: MarkupKind) -> bool {
        match self {
            MarkupFilter::All => true,
            MarkupFilter::Notes => kind == MarkupKind::Note,
            MarkupFilter::Highlights => kind != MarkupKind::Note,
            // Shapes are not worker annotations; the viewer keeps them
            // visible only under its own filter.
            MarkupFilter::Shapes => false,
        }
    }

    /// Whether session-carried canvas shapes (#443) survive this filter.
    pub fn matches_shapes(self) -> bool {
        matches!(self, MarkupFilter::All | MarkupFilter::Shapes)
    }

    /// The next filter in chip order
    /// (All → Notes → Highlights → Shapes → All).
    pub fn cycle(self) -> MarkupFilter {
        match self {
            MarkupFilter::All => MarkupFilter::Notes,
            MarkupFilter::Notes => MarkupFilter::Highlights,
            MarkupFilter::Highlights => MarkupFilter::Shapes,
            MarkupFilter::Shapes => MarkupFilter::All,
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
pub fn point_in_box(x: f64, y: f64, visible: (f64, f64, f64, f64), quarters: u8) -> (f64, f64) {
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

// --- Canvas drawing tools (#443): the shared shape primitive model ---
//
// Shapes live in normalized page space (`0.0..=1.0`, `y` from the top),
// exactly like the drag rectangles above, so every screen mapping and
// rotation conversion reuses the same two helpers. The pdfium worker turns
// each shape into one path object baked into page content through the same
// staged-write pipeline the page edits use; this module stays GPUI-free
// and pdfium-free.

/// The markup primitives the PDF and image viewers share (#443, #454).
/// Bounded kinds drag from one corner to its opposite (`Corners`
/// geometry); `Ink` and `Polygon` carry a bounded point list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ShapeKind {
    Rectangle,
    Square,
    Oval,
    Circle,
    Line,
    Arrow,
    Ink,
    /// A closed polygon through its points.
    Polygon,
    /// A five-pointed star inscribed in its box.
    Star,
    /// A speech bubble with a tail toward the lower left.
    Bubble,
    /// A free-text box.
    Text,
    /// A magnifier callout: the circle in its box shows the content under
    /// it at [`LOUPE_MAGNIFICATION`].
    Loupe,
}

impl ShapeKind {
    /// The toolbar's and sidebar's noun for one shape kind.
    pub fn label(self) -> &'static str {
        match self {
            ShapeKind::Rectangle => "Rectangle",
            ShapeKind::Square => "Square",
            ShapeKind::Oval => "Oval",
            ShapeKind::Circle => "Circle",
            ShapeKind::Line => "Line",
            ShapeKind::Arrow => "Arrow",
            ShapeKind::Ink => "Ink",
            ShapeKind::Polygon => "Polygon",
            ShapeKind::Star => "Star",
            ShapeKind::Bubble => "Speech Bubble",
            ShapeKind::Text => "Text Box",
            ShapeKind::Loupe => "Loupe",
        }
    }

    /// Whether the kind drags a corner pair instead of accumulating ink.
    pub fn is_bounded(self) -> bool {
        !matches!(self, ShapeKind::Ink | ShapeKind::Polygon)
    }

    /// Square and Circle drags keep their extents equal, like holding
    /// Shift in a drawing app.
    fn constrained(self) -> bool {
        matches!(self, ShapeKind::Square | ShapeKind::Circle)
    }

    /// The rounded (ellipse) family of the bounded kinds. Shared with the
    /// image markup composite (#454), which rasterizes the same kinds in
    /// pixel space.
    pub fn elliptical(self) -> bool {
        matches!(self, ShapeKind::Oval | ShapeKind::Circle)
    }
}

/// One shape's placement in normalized page space. `Corners` carries the
/// two drag corners (or, for `Line`/`Arrow`, the two endpoints) in raw
/// drag order — `bounds` normalizes; `Ink` carries the ordered point list.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ShapeGeometry {
    Corners { from: (f64, f64), to: (f64, f64) },
    Ink { points: Vec<(f64, f64)> },
}

// Every coordinate enters through clamped drag helpers and never leaves
// `0.0..=1.0`; non-finite input is dropped at the boundary, so the
// derived `PartialEq` never compares NaNs.
impl Eq for ShapeGeometry {}

/// The stroke width (in PDF points) every baked shape uses.
pub const SHAPE_STROKE_POINTS: f64 = 2.0;

/// The smallest extent (normalized) a bounded shape commit accepts; a
/// smaller drag is a click, not a shape.
pub const MIN_SHAPE_EXTENT: f64 = 0.01;

/// The largest ink point list one stroke may carry, so a runaway drag
/// cannot bloat either the overlay or the saved PDF.
pub const MAX_INK_POINTS: usize = 96;

/// The minimum normalized spacing between adjacent ink points; closer
/// samples collapse into one point.
pub const MIN_INK_SPACING: f64 = 0.004;

/// The arrow head length in PDF points, clamped to this range so short
/// arrows stay drawable and long arrows keep a proportionate head.
pub const ARROW_HEAD_MIN_POINTS: f64 = 10.0;
pub const ARROW_HEAD_MAX_POINTS: f64 = 16.0;

/// The loupe's fixed magnification.
pub const LOUPE_MAGNIFICATION: f64 = 2.0;
/// The fewest vertices a polygon accepts.
pub const MIN_POLY_POINTS: usize = 3;
/// The longest free-text box accepted.
pub const MAX_TEXT_CHARS: usize = 1000;
/// Line widths in points, in the order the restyle verb cycles them.
pub const LINE_WIDTHS: [u8; 4] = [1, 2, 4, 8];
/// Text box borders: none first, since a text box starts without one.
pub const BORDER_WIDTHS: [u8; 4] = [0, 1, 2, 4];
/// Text sizes in points.
pub const FONT_SIZES: [u8; 5] = [10, 14, 18, 24, 36];
/// Line height of free text, as a multiple of the font size.
pub const TEXT_LINE_HEIGHT: f64 = 1.2;
/// Inner margin of a text box, in points.
pub const TEXT_PADDING: f64 = 3.0;
/// The words a new text box holds until the user types.
pub const PLACEHOLDER_TEXT: &str = "Text";

/// How a shape is painted: `color` strokes it (and colors its text), this
/// carries the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ShapeStyle {
    pub fill: Option<MarkupColor>,
    /// Stroke or border width in points; `0` draws no border on a text box.
    pub width: u8,
    pub font_size: u8,
}

impl Default for ShapeStyle {
    fn default() -> Self {
        Self {
            fill: None,
            width: SHAPE_STROKE_POINTS as u8,
            font_size: FONT_SIZES[1],
        }
    }
}

impl ShapeStyle {
    /// The style a fresh shape of `kind` starts with.
    pub fn for_kind(kind: ShapeKind) -> Self {
        Self {
            width: if kind == ShapeKind::Text {
                0
            } else {
                SHAPE_STROKE_POINTS as u8
            },
            ..Self::default()
        }
    }
}

/// The value after `current` in `list`, wrapping.
fn next_of(list: &[u8], current: u8) -> u8 {
    let at = list.iter().position(|&value| value == current);
    list[at.map_or(0, |at| (at + 1) % list.len())]
}

/// One shape: its tool kind, its palette color, where it sits and how it is
/// painted.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CanvasShape {
    pub kind: ShapeKind,
    pub color: MarkupColor,
    pub geometry: ShapeGeometry,
    #[serde(default)]
    pub style: ShapeStyle,
    /// The words of a [`ShapeKind::Text`] box; empty for every other kind.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
}

// Coordinates are clamped at every entry point (see [`ShapeGeometry`]).
impl Eq for CanvasShape {}

fn finite_point(p: (f64, f64)) -> Option<(f64, f64)> {
    (p.0.is_finite() && p.1.is_finite()).then(|| (p.0.clamp(0., 1.), p.1.clamp(0., 1.)))
}

/// Squared distance from `p` to the segment `a`–`b`.
fn segment_distance_sq(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len_sq = dx * dx + dy * dy;
    let t = if len_sq <= f64::EPSILON {
        0.
    } else {
        ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len_sq
    }
    .clamp(0., 1.);
    let (cx, cy) = (a.0 + t * dx, a.1 + t * dy);
    (p.0 - cx).powi(2) + (p.1 - cy).powi(2)
}

impl CanvasShape {
    /// The normalized bounds box `(x, y, w, h)` covering the whole shape.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        match &self.geometry {
            ShapeGeometry::Corners { from, to } => (
                from.0.min(to.0),
                from.1.min(to.1),
                (from.0 - to.0).abs(),
                (from.1 - to.1).abs(),
            ),
            ShapeGeometry::Ink { points } => {
                let Some((first_x, first_y)) = points.first().copied() else {
                    return (0., 0., 0., 0.);
                };
                let (min_x, max_x, min_y, max_y) =
                    points
                        .iter()
                        .fold((first_x, first_x, first_y, first_y), |acc, p| {
                            (
                                acc.0.min(p.0),
                                acc.1.max(p.0),
                                acc.2.min(p.1),
                                acc.3.max(p.1),
                            )
                        });
                (min_x, min_y, max_x - min_x, max_y - min_y)
            }
        }
    }

    /// The shape translated by `(dx, dy)`, clamped so its bounds stay
    /// inside the page.
    pub fn moved(&self, dx: f64, dy: f64) -> CanvasShape {
        let (bx, by, bw, bh) = self.bounds();
        let clamped_x = dx.clamp(-bx, (1. - bx - bw).max(-bx));
        let clamped_y = dy.clamp(-by, (1. - by - bh).max(-by));
        let shift = |p: (f64, f64)| (p.0 + clamped_x, p.1 + clamped_y);
        CanvasShape {
            geometry: match &self.geometry {
                ShapeGeometry::Corners { from, to } => ShapeGeometry::Corners {
                    from: shift(*from),
                    to: shift(*to),
                },
                ShapeGeometry::Ink { points } => ShapeGeometry::Ink {
                    points: points.iter().map(|&p| shift(p)).collect(),
                },
            },
            ..self.clone()
        }
    }

    /// Drag one bounds-corner handle. Handles are `0` top-left, `1`
    /// top-right, `2` bottom-left, `3` bottom-right; the opposite corner
    /// stays fixed. Line and Arrow shapes treat `0` as the `from`
    /// endpoint and the rest as the `to` endpoint. Ink scales its points
    /// about the fixed opposite corner.
    pub fn resized(&self, handle: usize, to: (f64, f64)) -> CanvasShape {
        let Some(point) = finite_point(to) else {
            return self.clone();
        };
        match &self.geometry {
            ShapeGeometry::Corners { from, to: other } => match self.kind {
                ShapeKind::Line | ShapeKind::Arrow => {
                    let (a, b) = (*from, *other);
                    CanvasShape {
                        geometry: ShapeGeometry::Corners {
                            from: if handle == 0 { point } else { a },
                            to: if handle == 0 { b } else { point },
                        },
                        ..self.clone()
                    }
                }
                _ => {
                    let (bx, by, bw, bh) = self.bounds();
                    let fixed = (
                        if handle == 0 || handle == 2 {
                            bx + bw
                        } else {
                            bx
                        },
                        if handle == 0 || handle == 1 {
                            by + bh
                        } else {
                            by
                        },
                    );
                    let (x0, y0) = (point.0.min(fixed.0), point.1.min(fixed.1));
                    let (x1, y1) = (point.0.max(fixed.0), point.1.max(fixed.1));
                    CanvasShape {
                        geometry: ShapeGeometry::Corners {
                            from: (x0, y0),
                            to: (x1, y1),
                        },
                        ..self.clone()
                    }
                }
            },
            ShapeGeometry::Ink { points } => {
                let (bx, by, bw, bh) = self.bounds();
                if bw <= f64::EPSILON || bh <= f64::EPSILON {
                    return self.clone();
                }
                let (fx, fy) = (
                    if handle == 0 || handle == 2 {
                        bx + bw
                    } else {
                        bx
                    },
                    if handle == 0 || handle == 1 {
                        by + bh
                    } else {
                        by
                    },
                );
                let scale_x = (point.0 - fx) / (if fx > bx { bx - fx } else { bx + bw - fx });
                let scale_y = (point.1 - fy) / (if fy > by { by - fy } else { by + bh - fy });
                CanvasShape {
                    geometry: ShapeGeometry::Ink {
                        points: points
                            .iter()
                            .map(|&(x, y)| ((x - fx) * scale_x + fx, (y - fy) * scale_y + fy))
                            .collect(),
                    },
                    ..self.clone()
                }
            }
        }
    }

    /// Whether a press at `point` (normalized) lands on this shape:
    /// interiors of bounded shapes hit; strokes (`Line`, `Arrow`, `Ink`)
    /// hit within `tolerance` of any segment.
    pub fn hit(&self, point: (f64, f64), tolerance: f64) -> bool {
        match &self.geometry {
            ShapeGeometry::Corners { from, to } => {
                let (bx, by, bw, bh) = self.bounds();
                match self.kind {
                    ShapeKind::Line | ShapeKind::Arrow => {
                        segment_distance_sq(point, *from, *to) <= tolerance * tolerance
                    }
                    _ => {
                        point.0 >= bx - tolerance
                            && point.0 <= bx + bw + tolerance
                            && point.1 >= by - tolerance
                            && point.1 <= by + bh + tolerance
                    }
                }
            }
            ShapeGeometry::Ink { points } => {
                if points.len() < 2 {
                    return false;
                }
                if self.kind == ShapeKind::Polygon
                    && (point_in_polygon(point, points)
                        || segment_distance_sq(point, points[points.len() - 1], points[0])
                            <= tolerance * tolerance)
                {
                    return true;
                }
                points.windows(2).any(|pair| {
                    segment_distance_sq(point, pair[0], pair[1]) <= tolerance * tolerance
                })
            }
        }
    }

    /// The shape through a per-point mapping (turns, flips, crops).
    #[must_use]
    pub fn mapped(&self, map: impl Fn((f64, f64)) -> (f64, f64)) -> CanvasShape {
        CanvasShape {
            geometry: match &self.geometry {
                ShapeGeometry::Corners { from, to } => ShapeGeometry::Corners {
                    from: map(*from),
                    to: map(*to),
                },
                ShapeGeometry::Ink { points } => ShapeGeometry::Ink {
                    points: points.iter().map(|&p| map(p)).collect(),
                },
            },
            ..self.clone()
        }
    }

    /// The shape turned `quarters` clockwise with its page.
    #[must_use]
    pub fn turned(&self, quarters: i32) -> CanvasShape {
        self.mapped(|(x, y)| match quarters.rem_euclid(4) {
            1 => (1. - y, x),
            2 => (1. - x, 1. - y),
            3 => (y, 1. - x),
            _ => (x, y),
        })
    }

    /// The next fill: none, then each palette color.
    #[must_use]
    pub fn with_next_fill(&self) -> CanvasShape {
        let mut next = self.clone();
        next.style.fill = match self.style.fill {
            None => Some(PALETTE[0]),
            Some(color) => PALETTE
                .iter()
                .position(|&entry| entry == color)
                .and_then(|at| PALETTE.get(at + 1))
                .copied(),
        };
        next
    }

    /// The next line or border width.
    #[must_use]
    pub fn with_next_width(&self) -> CanvasShape {
        let mut next = self.clone();
        let widths: &[u8] = if self.kind == ShapeKind::Text {
            &BORDER_WIDTHS
        } else {
            &LINE_WIDTHS
        };
        next.style.width = next_of(widths, self.style.width);
        next
    }

    /// The next text size.
    #[must_use]
    pub fn with_next_font_size(&self) -> CanvasShape {
        let mut next = self.clone();
        next.style.font_size = next_of(&FONT_SIZES, self.style.font_size);
        next
    }

    /// The closed or open polylines that draw the shape, in normalized
    /// page space, as `(points, closed)`. `aspect` is the page's width over
    /// height, which keeps circles round and arrow heads symmetric.
    pub fn outline(&self, aspect: f64) -> Vec<(Vec<(f64, f64)>, bool)> {
        let aspect = if aspect.is_finite() && aspect > 0. {
            aspect
        } else {
            1.
        };
        let (x, y, w, h) = self.bounds();
        match &self.geometry {
            ShapeGeometry::Ink { points } => {
                vec![(points.clone(), self.kind == ShapeKind::Polygon)]
            }
            ShapeGeometry::Corners { from, to } => match self.kind {
                ShapeKind::Line => vec![(vec![*from, *to], false)],
                ShapeKind::Arrow => {
                    let (a, b) = ((from.0 * aspect, from.1), (to.0 * aspect, to.1));
                    let head = (b.0 - a.0).hypot(b.1 - a.1).min(0.1) * 0.25;
                    let angle = (b.1 - a.1).atan2(b.0 - a.0) + std::f64::consts::PI;
                    let side = |offset: f64| {
                        let at = angle + offset.to_radians();
                        ((b.0 + head * at.cos()) / aspect, b.1 + head * at.sin())
                    };
                    vec![
                        (vec![*from, *to], false),
                        (vec![side(25.), *to, side(-25.)], false),
                    ]
                }
                ShapeKind::Oval | ShapeKind::Circle => {
                    vec![(ellipse_points(x + w / 2., y + h / 2., w / 2., h / 2.), true)]
                }
                ShapeKind::Loupe => {
                    let radius = (w * aspect).min(h) / 2.;
                    vec![(
                        ellipse_points(x + w / 2., y + h / 2., radius / aspect, radius),
                        true,
                    )]
                }
                ShapeKind::Star => vec![(star_points((x, y, w, h)), true)],
                ShapeKind::Bubble => vec![(bubble_points((x, y, w, h)), true)],
                _ => vec![(vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)], true)],
            },
        }
    }

    /// Whether the geometry is drawable: finite, in-page, and large
    /// enough to be a shape rather than a click. A text box needs words.
    pub fn is_valid(&self) -> bool {
        if self.kind == ShapeKind::Text
            && (self.text.is_empty() || self.text.chars().count() > MAX_TEXT_CHARS)
        {
            return false;
        }
        match &self.geometry {
            ShapeGeometry::Corners { from, to } => {
                let (Some(from), Some(to)) = (finite_point(*from), finite_point(*to)) else {
                    return false;
                };
                let (dx, dy) = ((from.0 - to.0).abs(), (from.1 - to.1).abs());
                let extent = if self.kind.constrained() {
                    dx.min(dy)
                } else if matches!(self.kind, ShapeKind::Line | ShapeKind::Arrow) {
                    dx.max(dy)
                } else {
                    dx.min(dy)
                };
                extent >= MIN_SHAPE_EXTENT
            }
            ShapeGeometry::Ink { points } => {
                let fewest = if self.kind == ShapeKind::Polygon {
                    MIN_POLY_POINTS
                } else {
                    2
                };
                (fewest..=MAX_INK_POINTS).contains(&points.len())
                    && points.iter().all(|p| finite_point(*p).is_some())
            }
        }
    }
}

/// The drag gesture behind one shape: press to anchor, drag to grow,
/// release to finish. GPUI-free; the viewer feeds it pointer points in
/// normalized page space and reads [`ShapeDraft::shape`] on release.
#[derive(Clone, Debug)]
pub struct ShapeDraft {
    kind: ShapeKind,
    anchor: Option<(f64, f64)>,
    current: Option<(f64, f64)>,
    ink: Vec<(f64, f64)>,
}

impl ShapeDraft {
    pub fn begin(kind: ShapeKind) -> Self {
        Self {
            kind,
            anchor: None,
            current: None,
            ink: Vec::new(),
        }
    }

    /// The tool this draft draws.
    pub fn kind(&self) -> ShapeKind {
        self.kind
    }

    /// Anchor the press (the first ink point, or the first drag corner).
    pub fn press(&mut self, point: (f64, f64)) {
        let Some(p) = finite_point(point) else {
            return;
        };
        self.anchor = Some(p);
        match self.kind {
            ShapeKind::Ink | ShapeKind::Polygon => self.ink = vec![p],
            _ => self.current = Some(p),
        }
    }

    /// Grow the shape toward `point` (clamped into the page). Ink only
    /// accumulates points at least [`MIN_INK_SPACING`] apart, up to
    /// [`MAX_INK_POINTS`]; constrained kinds keep their extents equal.
    pub fn drag(&mut self, point: (f64, f64)) {
        let Some(p) = finite_point(point) else {
            return;
        };
        match self.kind {
            ShapeKind::Ink | ShapeKind::Polygon => {
                let spaced = self
                    .ink
                    .last()
                    .is_none_or(|last| (p.0 - last.0).hypot(p.1 - last.1) >= MIN_INK_SPACING);
                if spaced && self.ink.len() < MAX_INK_POINTS {
                    self.ink.push(p);
                }
            }
            _ => {
                if let Some(anchor) = self.anchor {
                    let (dx, dy) = (p.0 - anchor.0, p.1 - anchor.1);
                    let to = if self.kind.constrained() {
                        let extent = dx.abs().min(dy.abs());
                        (
                            anchor.0 + dx.signum() * extent,
                            anchor.1 + dy.signum() * extent,
                        )
                    } else {
                        p
                    };
                    self.current = Some(to);
                }
            }
        }
    }

    /// The geometry as it stands right now, for the live overlay preview.
    pub fn geometry(&self) -> Option<ShapeGeometry> {
        Some(match self.kind {
            ShapeKind::Ink | ShapeKind::Polygon => ShapeGeometry::Ink {
                points: self.ink.clone(),
            },
            _ => ShapeGeometry::Corners {
                from: self.anchor?,
                to: self.current?,
            },
        })
    }

    /// The finished shape, or `None` while the draft is still too small
    /// to count as a shape (a click, not a draw).
    pub fn shape(&self, color: MarkupColor) -> Option<CanvasShape> {
        let shape = CanvasShape {
            kind: self.kind,
            color,
            geometry: self.geometry()?,
            style: ShapeStyle::for_kind(self.kind),
            text: if self.kind == ShapeKind::Text {
                PLACEHOLDER_TEXT.to_owned()
            } else {
                String::new()
            },
        };
        shape.is_valid().then_some(shape)
    }
}

/// One shape's geometry in unrotated PDF points, ready for the worker to
/// bake into page content as exactly one path object.
#[derive(Clone, Debug, PartialEq)]
pub enum ShapePath {
    Rect {
        l: f64,
        b: f64,
        r: f64,
        t: f64,
    },
    Ellipse {
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
    },
    /// Open stroked sub-paths; each starts a new `move_to`. One shape
    /// maps to exactly one `Stroke` (a line's shaft, an arrow's shaft
    /// plus head strokes, or an ink stroke's whole point list).
    Stroke {
        subpaths: Vec<Vec<(f64, f64)>>,
    },
    /// A closed, fillable outline.
    Polygon {
        points: Vec<(f64, f64)>,
    },
}

/// The two arrow-head strokes for a shaft from `(x0, y0)` to the tip
/// `(x1, y1)`: one per side, at a fixed angle, clamped in length.
fn arrow_subpaths(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<Vec<(f64, f64)>> {
    const HEAD_ANGLE: f64 = 25.0_f64.to_radians();
    let length = (x1 - x0).hypot(y1 - y0);
    let head = length.clamp(ARROW_HEAD_MIN_POINTS, ARROW_HEAD_MAX_POINTS);
    let angle = (y1 - y0).atan2(x1 - x0);
    let side = |offset: f64| {
        let a = angle + std::f64::consts::PI + offset;
        (x1 + head * a.cos(), y1 + head * a.sin())
    };
    vec![
        vec![(x0, y0), (x1, y1)],
        vec![(x1, y1), side(HEAD_ANGLE)],
        vec![(x1, y1), side(-HEAD_ANGLE)],
    ]
}

/// Convert a shape into its PDF-point path. The page box conversion —
/// including rotation undo and clamping into the visible box — reuses the
/// same mapping the text-markup quads go through. `None` for a degenerate
/// page box.
pub fn shape_paths_in_points(
    shape: &CanvasShape,
    visible: (f64, f64, f64, f64),
    quarters: u8,
) -> Option<Vec<ShapePath>> {
    let (l, b, r, t) = visible;
    if !(l.is_finite() && b.is_finite() && r.is_finite() && t.is_finite()) || l >= r || b >= t {
        return None;
    }
    let mapped = |p: (f64, f64)| point_in_box(p.0, p.1, visible, quarters);
    let aspect = {
        let (w, h) = (r - l, t - b);
        if quarters % 2 == 1 { h / w } else { w / h }
    };
    let outline_path = || ShapePath::Polygon {
        points: shape
            .outline(aspect)
            .into_iter()
            .flat_map(|(points, _)| points)
            .map(mapped)
            .collect(),
    };
    let path = match &shape.geometry {
        ShapeGeometry::Corners { .. }
            if matches!(shape.kind, ShapeKind::Star | ShapeKind::Bubble) =>
        {
            outline_path()
        }
        // A text box paints a frame only when it has a border or a fill;
        // its words are text objects the worker adds.
        ShapeGeometry::Corners { .. }
            if shape.kind == ShapeKind::Text
                && shape.style.width == 0
                && shape.style.fill.is_none() =>
        {
            return Some(Vec::new());
        }
        ShapeGeometry::Corners { from, to } if shape.kind == ShapeKind::Loupe => {
            let (x0, y0) = mapped(*from);
            let (x1, y1) = mapped(*to);
            let radius = (x1 - x0).abs().min((y1 - y0).abs()) / 2.;
            ShapePath::Ellipse {
                cx: (x0 + x1) / 2.,
                cy: (y0 + y1) / 2.,
                rx: radius,
                ry: radius,
            }
        }
        ShapeGeometry::Corners { from, to } => {
            let (x0, y0) = mapped(*from);
            let (x1, y1) = mapped(*to);
            match shape.kind {
                kind if kind.elliptical() => ShapePath::Ellipse {
                    cx: (x0 + x1) / 2.,
                    cy: (y0 + y1) / 2.,
                    rx: (x1 - x0).abs() / 2.,
                    ry: (y1 - y0).abs() / 2.,
                },
                ShapeKind::Line => ShapePath::Stroke {
                    subpaths: vec![vec![(x0, y0), (x1, y1)]],
                },
                ShapeKind::Arrow => ShapePath::Stroke {
                    subpaths: arrow_subpaths(x0, y0, x1, y1),
                },
                _ => ShapePath::Rect {
                    l: x0.min(x1),
                    b: y0.min(y1),
                    r: x0.max(x1),
                    t: y0.max(y1),
                },
            }
        }
        ShapeGeometry::Ink { .. } if shape.kind == ShapeKind::Polygon => outline_path(),
        ShapeGeometry::Ink { points } => ShapePath::Stroke {
            subpaths: vec![points.iter().map(|&p| mapped(p)).collect()],
        },
    };
    Some(vec![path])
}

fn point_in_polygon(p: (f64, f64), points: &[(f64, f64)]) -> bool {
    let mut inside = false;
    let mut j = points.len().saturating_sub(1);
    for (i, &(xi, yi)) in points.iter().enumerate() {
        let (xj, yj) = points[j];
        if ((yi > p.1) != (yj > p.1)) && p.0 < (xj - xi) * (p.1 - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn ellipse_points(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<(f64, f64)> {
    (0..48)
        .map(|i| {
            let at = f64::from(i) / 48. * std::f64::consts::TAU;
            (cx + rx * at.cos(), cy + ry * at.sin())
        })
        .collect()
}

/// The ten vertices of a five-point star inscribed in `(x, y, w, h)`, the
/// top point up.
pub fn star_points((x, y, w, h): (f64, f64, f64, f64)) -> Vec<(f64, f64)> {
    const INNER: f64 = 0.4;
    let (cx, cy) = (x + w / 2., y + h / 2.);
    (0..10)
        .map(|i| {
            let angle = std::f64::consts::FRAC_PI_2 - f64::from(i) * std::f64::consts::PI / 5.;
            let scale = if i % 2 == 0 { 1. } else { INNER };
            (
                cx + w / 2. * scale * angle.cos(),
                cy - h / 2. * scale * angle.sin(),
            )
        })
        .collect()
}

/// A speech bubble: a body over the top of the box and a tail to its
/// lower left, as one outline.
pub fn bubble_points((x, y, w, h): (f64, f64, f64, f64)) -> Vec<(f64, f64)> {
    let body = y + h * 0.72;
    vec![
        (x, y),
        (x + w, y),
        (x + w, body),
        (x + w * 0.45, body),
        (x + w * 0.05, y + h),
        (x + w * 0.22, body),
        (x, body),
    ]
}

/// Break `text` into the lines of a box `width` × `height` points at
/// `font_size`, wrapping at words and dropping what does not fit. The
/// width estimate is Helvetica's average advance, so the bake and the
/// overlay agree without font metrics. Never empty.
pub fn wrap_text(text: &str, width: f64, height: f64, font_size: u8) -> Vec<String> {
    let size = f64::from(font_size.max(1));
    let columns = (((width - 2. * TEXT_PADDING) / (size * 0.55)).floor()).max(1.) as usize;
    let rows = (((height - TEXT_PADDING) / (size * TEXT_LINE_HEIGHT)).floor()).max(1.) as usize;
    let mut lines: Vec<String> = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let mut word: Vec<char> = word.chars().collect();
            if !line.is_empty() && line.chars().count() + 1 + word.len() > columns {
                lines.push(std::mem::take(&mut line));
            }
            while word.len() > columns {
                lines.push(word.drain(..columns).collect());
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.extend(word);
        }
        lines.push(line);
    }
    lines.truncate(rows);
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// How many page objects the bake draws `shape` as on a page `width` ×
/// `height` points as rendered. A text box is its frame, when it has one,
/// plus a text object per non-blank line; a loupe is its magnified image
/// and its ring.
pub fn baked_object_count(shape: &CanvasShape, width: f64, height: f64) -> usize {
    match shape.kind {
        ShapeKind::Loupe => 2,
        ShapeKind::Text => {
            let frame = usize::from(shape.style.width > 0 || shape.style.fill.is_some());
            let (_, _, w, h) = shape.bounds();
            frame
                + wrap_text(&shape.text, w * width, h * height, shape.style.font_size)
                    .iter()
                    .filter(|line| !line.trim().is_empty())
                    .count()
        }
        _ => 1,
    }
}

/// Smart shapes: read a freehand stroke as the line, rectangle, oval or
/// polygon it approximates. Anything else stays the sketch it was.
/// `aspect` is the page's width over height.
pub fn smart_shape(ink: &CanvasShape, aspect: f64) -> CanvasShape {
    let ShapeGeometry::Ink { points } = &ink.geometry else {
        return ink.clone();
    };
    if ink.kind != ShapeKind::Ink || points.len() < 2 {
        return ink.clone();
    }
    let scaled: Vec<(f64, f64)> = points.iter().map(|&(x, y)| (x * aspect, y)).collect();
    let (bx, by, bw, bh) = ink.bounds();
    let size = (bw * aspect).hypot(bh);
    let (first, last) = (scaled[0], scaled[scaled.len() - 1]);
    let gap = (first.0 - last.0).hypot(first.1 - last.1);
    let worst = |a: (f64, f64), b: (f64, f64)| {
        scaled
            .iter()
            .map(|&p| segment_distance_sq(p, a, b).sqrt())
            .fold(0., f64::max)
    };
    let bounded = |kind| CanvasShape {
        kind,
        geometry: ShapeGeometry::Corners {
            from: (bx, by),
            to: (bx + bw, by + bh),
        },
        ..ink.clone()
    };
    if gap > size * 0.2 {
        return if worst(first, last) <= size * 0.06 {
            CanvasShape {
                kind: ShapeKind::Line,
                geometry: ShapeGeometry::Corners {
                    from: points[0],
                    to: points[points.len() - 1],
                },
                ..ink.clone()
            }
        } else {
            ink.clone()
        };
    }
    let corners = simplify(&scaled, size * 0.08);
    // The closing point repeats the first.
    let mut corners: Vec<(f64, f64)> = corners;
    if corners.len() > 1 {
        let (a, b) = (corners[0], corners[corners.len() - 1]);
        if (a.0 - b.0).hypot(a.1 - b.1) <= size * 0.2 {
            corners.pop();
        }
    }
    let (w, h) = (bw * aspect, bh);
    if w <= f64::EPSILON || h <= f64::EPSILON {
        return ink.clone();
    }
    let (cx, cy) = (bx * aspect + w / 2., by + h / 2.);
    let mean = |error: &dyn Fn((f64, f64)) -> f64| {
        scaled.iter().map(|&p| error(p)).sum::<f64>() / scaled.len() as f64
    };
    let oval = mean(&|p| {
        let r = ((p.0 - cx) / (w / 2.)).hypot((p.1 - cy) / (h / 2.));
        (r - 1.).abs() * w.min(h) / 2.
    });
    let rect = mean(&|p| {
        let dx = (p.0 - cx).abs() - w / 2.;
        let dy = (p.1 - cy).abs() - h / 2.;
        dx.abs().min(dy.abs())
    });
    if oval.min(rect) <= size * 0.03 {
        return bounded(if oval < rect {
            ShapeKind::Oval
        } else {
            ShapeKind::Rectangle
        });
    }
    if (MIN_POLY_POINTS..=8).contains(&corners.len()) {
        return CanvasShape {
            kind: ShapeKind::Polygon,
            geometry: ShapeGeometry::Ink {
                points: corners.iter().map(|&(x, y)| (x / aspect, y)).collect(),
            },
            ..ink.clone()
        };
    }
    ink.clone()
}

/// Ramer–Douglas–Peucker: the corners of a stroke.
fn simplify(points: &[(f64, f64)], tolerance: f64) -> Vec<(f64, f64)> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let (first, last) = (points[0], points[points.len() - 1]);
    let (at, distance) = points
        .iter()
        .enumerate()
        .map(|(i, &p)| (i, segment_distance_sq(p, first, last).sqrt()))
        .fold(
            (0, 0.),
            |best, next| {
                if next.1 > best.1 { next } else { best }
            },
        );
    if distance <= tolerance {
        return vec![first, last];
    }
    let mut left = simplify(&points[..=at], tolerance);
    left.pop();
    left.extend(simplify(&points[at..], tolerance));
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sketch(points: Vec<(f64, f64)>) -> CanvasShape {
        CanvasShape {
            kind: ShapeKind::Ink,
            color: DEFAULT_COLOR,
            geometry: ShapeGeometry::Ink { points },
            style: ShapeStyle::default(),
            text: String::new(),
        }
    }

    /// Points along the closed or open path through `corners`.
    fn traced(corners: &[(f64, f64)]) -> Vec<(f64, f64)> {
        corners
            .windows(2)
            .flat_map(|pair| {
                (0..12).map(move |i| {
                    let t = f64::from(i) / 12.;
                    (
                        pair[0].0 + (pair[1].0 - pair[0].0) * t,
                        pair[0].1 + (pair[1].1 - pair[0].1) * t,
                    )
                })
            })
            .chain(corners.last().copied())
            .collect()
    }

    #[test]
    fn smart_shapes_read_lines_rectangles_ovals_and_triangles() {
        let line = sketch(traced(&[(0.1, 0.1), (0.6, 0.4)]));
        assert_eq!(smart_shape(&line, 1.).kind, ShapeKind::Line);
        let square = [(0.2, 0.2), (0.6, 0.2), (0.6, 0.6), (0.2, 0.6), (0.2, 0.2)];
        assert_eq!(
            smart_shape(&sketch(traced(&square)), 1.).kind,
            ShapeKind::Rectangle
        );
        let round = sketch(
            (0..=40)
                .map(|i| {
                    let at = f64::from(i) / 40. * std::f64::consts::TAU;
                    (0.5 + 0.2 * at.cos(), 0.5 + 0.2 * at.sin())
                })
                .collect(),
        );
        assert_eq!(smart_shape(&round, 1.).kind, ShapeKind::Oval);
        let triangle = [(0.5, 0.2), (0.8, 0.7), (0.2, 0.7), (0.5, 0.2)];
        let read = smart_shape(&sketch(traced(&triangle)), 1.);
        assert_eq!(read.kind, ShapeKind::Polygon);
        assert!(read.is_valid());
        let scribble = sketch(traced(&[(0.1, 0.1), (0.3, 0.4), (0.4, 0.1), (0.7, 0.5)]));
        assert_eq!(smart_shape(&scribble, 1.), scribble);
    }

    #[test]
    fn text_wraps_at_words_within_the_box() {
        assert_eq!(
            wrap_text("alpha beta gamma\ndelta", 70., 200., 10),
            ["alpha beta", "gamma", "delta"]
        );
        assert_eq!(wrap_text("abcdefghijklmnop", 39., 200., 10).len(), 3);
        assert_eq!(wrap_text("one two three", 500., 1., 10).len(), 1);
        assert_eq!(wrap_text("", 100., 100., 10), [""]);
    }

    #[test]
    fn restyle_cycles_and_a_turn_keeps_the_box_on_its_content() {
        let shape = ShapeDraft {
            kind: ShapeKind::Star,
            anchor: Some((0.1, 0.2)),
            current: Some((0.3, 0.6)),
            ink: Vec::new(),
        }
        .shape(DEFAULT_COLOR)
        .expect("star");
        assert_eq!(shape.with_next_fill().style.fill, Some(PALETTE[0]));
        assert_eq!(shape.with_next_width().style.width, 4);
        assert_eq!(shape.with_next_font_size().style.font_size, 18);
        let (x, y, w, h) = shape.turned(1).bounds();
        assert!((x - 0.4).abs() < 1e-9 && (y - 0.1).abs() < 1e-9);
        assert!((w - 0.4).abs() < 1e-9 && (h - 0.2).abs() < 1e-9);
        assert_eq!(shape.turned(4), shape);
    }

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
        // Shapes are their own chip: no worker annotation matches it, and
        // session shapes survive under All and Shapes only.
        assert!(!MarkupFilter::Shapes.matches(MarkupKind::Note));
        assert!(!MarkupFilter::Shapes.matches(MarkupKind::Highlight));
        assert!(MarkupFilter::All.matches_shapes());
        assert!(MarkupFilter::Shapes.matches_shapes());
        assert!(!MarkupFilter::Notes.matches_shapes());
        assert!(!MarkupFilter::Highlights.matches_shapes());
        assert_eq!(
            MarkupFilter::default(),
            MarkupFilter::All,
            "the sidebar opens unfiltered"
        );
        assert_eq!(MarkupFilter::All.cycle(), MarkupFilter::Notes);
        assert_eq!(MarkupFilter::Notes.cycle(), MarkupFilter::Highlights);
        assert_eq!(MarkupFilter::Highlights.cycle(), MarkupFilter::Shapes);
        assert_eq!(MarkupFilter::Shapes.cycle(), MarkupFilter::All);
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

    // --- Canvas drawing tools (#443): the pure shape model ---

    #[test]
    fn shape_kinds_name_their_tools_and_drag_families() {
        assert_eq!(ShapeKind::Rectangle.label(), "Rectangle");
        assert_eq!(ShapeKind::Square.label(), "Square");
        assert_eq!(ShapeKind::Oval.label(), "Oval");
        assert_eq!(ShapeKind::Circle.label(), "Circle");
        assert_eq!(ShapeKind::Line.label(), "Line");
        assert_eq!(ShapeKind::Arrow.label(), "Arrow");
        assert_eq!(ShapeKind::Ink.label(), "Ink");
        // Bounded kinds drag from one corner to its opposite; ink
        // accumulates a bounded point list instead.
        assert!(ShapeKind::Rectangle.is_bounded());
        assert!(ShapeKind::Arrow.is_bounded());
        assert!(!ShapeKind::Ink.is_bounded());
    }

    #[test]
    fn shape_drags_grow_from_the_anchor_and_clamp_to_the_page() {
        let mut draft = ShapeDraft::begin(ShapeKind::Rectangle);
        assert!(draft.geometry().is_none(), "no geometry before the press");
        draft.press((0.3, 0.4));
        assert_eq!(
            draft.geometry(),
            Some(ShapeGeometry::Corners {
                from: (0.3, 0.4),
                to: (0.3, 0.4)
            })
        );
        draft.drag((0.6, 0.2));
        assert_eq!(
            draft.geometry(),
            Some(ShapeGeometry::Corners {
                from: (0.3, 0.4),
                to: (0.6, 0.2)
            })
        );
        // The drag point clamps into the page; the anchor stays put.
        draft.drag((2.0, -1.0));
        assert_eq!(
            draft.geometry(),
            Some(ShapeGeometry::Corners {
                from: (0.3, 0.4),
                to: (1.0, 0.0)
            })
        );
    }

    #[test]
    fn square_and_circle_drags_stay_equal_sized() {
        let mut draft = ShapeDraft::begin(ShapeKind::Square);
        draft.press((0.2, 0.2));
        // The smaller signed extent wins: 0.3 wide, 0.2 tall → 0.2 × 0.2.
        draft.drag((0.5, 0.4));
        assert_eq!(
            draft.geometry(),
            Some(ShapeGeometry::Corners {
                from: (0.2, 0.2),
                to: (0.4, 0.4)
            })
        );
        // Negative directions keep the signed extent symmetric.
        draft.drag((0.0, 0.35));
        assert!(
            matches!(draft.geometry(), Some(ShapeGeometry::Corners { to, .. }) if (to.0 - 0.05).abs() < 1e-9 && (to.1 - 0.35).abs() < 1e-9),
            "the signed extent stays symmetric"
        );

        // Circles constrain the same way.
        let mut draft = ShapeDraft::begin(ShapeKind::Circle);
        draft.press((0.5, 0.5));
        draft.drag((0.8, 0.6));
        assert_eq!(
            draft.geometry(),
            Some(ShapeGeometry::Corners {
                from: (0.5, 0.5),
                to: (0.6, 0.6)
            })
        );
    }

    #[test]
    fn tiny_drags_are_rejected_as_degenerate() {
        let mut draft = ShapeDraft::begin(ShapeKind::Rectangle);
        draft.press((0.5, 0.5));
        draft.drag((0.502, 0.502));
        assert!(
            draft.shape(DEFAULT_COLOR).is_none(),
            "a click is not a shape"
        );
        // A real drag produces the shape in its constrained color.
        draft.drag((0.55, 0.58));
        let shape = draft.shape(DEFAULT_COLOR).unwrap();
        assert_eq!(shape.kind, ShapeKind::Rectangle);
        assert_eq!(shape.color, DEFAULT_COLOR);
        // Lines only need length on one axis.
        let mut draft = ShapeDraft::begin(ShapeKind::Line);
        draft.press((0.5, 0.5));
        draft.drag((0.7, 0.5));
        assert!(draft.shape(DEFAULT_COLOR).is_some());
    }

    #[test]
    fn ink_accumulates_spaced_bounded_points() {
        let mut draft = ShapeDraft::begin(ShapeKind::Ink);
        draft.press((0.1, 0.1));
        // A dense input stream still yields one point per minimum spacing.
        for i in 1..=(MAX_INK_POINTS + 200) {
            draft.drag((0.1 + MIN_INK_SPACING * i as f64 * 0.5, 0.1));
        }
        let shape = draft.shape(DEFAULT_COLOR).unwrap();
        match shape.geometry {
            ShapeGeometry::Ink { points } => {
                assert!(points.len() <= MAX_INK_POINTS, "the list is bounded");
                assert_eq!(points.first(), Some(&(0.1, 0.1)));
                for pair in points.windows(2) {
                    let dx = pair[1].0 - pair[0].0;
                    let dy = pair[1].1 - pair[0].1;
                    assert!(
                        (dx * dx + dy * dy).sqrt() >= MIN_INK_SPACING - 1e-9,
                        "adjacent points keep the minimum spacing"
                    );
                }
            }
            other => panic!("ink geometry, got {other:?}"),
        }
        // Points closer than the spacing never accumulate.
        let mut draft = ShapeDraft::begin(ShapeKind::Ink);
        draft.press((0.5, 0.5));
        draft.drag((0.5 + MIN_INK_SPACING / 4., 0.5));
        assert_eq!(
            draft.geometry(),
            Some(ShapeGeometry::Ink {
                points: vec![(0.5, 0.5)]
            })
        );
    }

    fn bounds(shape: &CanvasShape) -> (f64, f64, f64, f64) {
        shape.bounds()
    }

    fn test_rect() -> CanvasShape {
        CanvasShape {
            kind: ShapeKind::Rectangle,
            color: DEFAULT_COLOR,
            geometry: ShapeGeometry::Corners {
                from: (0.1, 0.2),
                to: (0.4, 0.5),
            },
            style: Default::default(),
            text: Default::default(),
        }
    }

    #[test]
    fn bounds_cover_the_whole_shape_ink_included() {
        let box_of = |shape: &CanvasShape| shape.bounds();
        let approx_box = |b: (f64, f64, f64, f64)| {
            [b.0, b.1, b.2, b.3]
                .iter()
                .zip([0.1, 0.2, 0.3, 0.3])
                .all(|(v, e)| (v - e).abs() < 1e-9)
        };
        assert!(approx_box(box_of(&test_rect())));
        // Reversed corners still produce the normalized bounds box.
        let flipped = CanvasShape {
            geometry: ShapeGeometry::Corners {
                from: (0.4, 0.5),
                to: (0.1, 0.2),
            },
            ..test_rect()
        };
        assert!(approx_box(box_of(&flipped)));
        let ink = CanvasShape {
            kind: ShapeKind::Ink,
            geometry: ShapeGeometry::Ink {
                points: vec![(0.2, 0.1), (0.5, 0.4), (0.3, 0.6)],
            },
            ..test_rect()
        };
        let (x, y, w, h) = box_of(&ink);
        assert!((x - 0.2).abs() < 1e-9 && (y - 0.1).abs() < 1e-9);
        assert!((w - 0.3).abs() < 1e-9 && (h - 0.5).abs() < 1e-9);
    }

    #[test]
    fn moving_a_shape_clamps_it_inside_the_page() {
        let corner_shape = CanvasShape {
            kind: ShapeKind::Rectangle,
            geometry: ShapeGeometry::Corners {
                from: (0.8, 0.8),
                to: (0.9, 0.9),
            },
            ..test_rect()
        };
        // A move past the page edge clamps the whole bounds box inside.
        let moved = corner_shape.moved(0.5, 0.5);
        let (x, y, w, h) = moved.bounds();
        assert!(
            (x - 0.9).abs() < 1e-9 && (y - 0.9).abs() < 1e-9,
            "the shape hugs the page edge: {x}, {y}"
        );
        assert!((w - 0.1).abs() < 1e-9 && (h - 0.1).abs() < 1e-9);
        assert_eq!(
            moved.geometry,
            ShapeGeometry::Corners {
                from: (0.9, 0.9),
                to: (1.0, 1.0)
            }
        );
        // Negative moves clamp at the origin the same way.
        let (x, y, w, h) = moved.moved(-2., -2.).bounds();
        assert!(x.abs() < 1e-9 && y.abs() < 1e-9);
        assert!((w - 0.1).abs() < 1e-9 && (h - 0.1).abs() < 1e-9);
    }

    #[test]
    fn resizing_moves_one_corner_of_the_bounds() {
        // Handle 0 is the top-left bounds corner: moving it keeps the
        // bottom-right fixed.
        let resized = test_rect().resized(0, (0.0, 0.0));
        assert_eq!(
            resized.geometry,
            ShapeGeometry::Corners {
                from: (0.0, 0.0),
                to: (0.4, 0.5)
            }
        );
        // Handle 3 is the bottom-right corner.
        let resized = test_rect().resized(3, (1.0, 1.0));
        assert_eq!(
            resized.geometry,
            ShapeGeometry::Corners {
                from: (0.1, 0.2),
                to: (1.0, 1.0)
            }
        );
        // Ink scales its points between the fixed opposite corner and the
        // dragged one.
        let ink = CanvasShape {
            kind: ShapeKind::Ink,
            geometry: ShapeGeometry::Ink {
                points: vec![(0.2, 0.2), (0.4, 0.4)],
            },
            ..test_rect()
        };
        let resized = ink.resized(3, (0.6, 0.6));
        match &resized.geometry {
            ShapeGeometry::Ink { points } => {
                assert_eq!(points.as_slice(), &[(0.2, 0.2), (0.6, 0.6)])
            }
            other => panic!("ink geometry, got {other:?}"),
        }
    }

    #[test]
    fn hit_testing_accepts_interiors_and_stroke_proximity() {
        let rect = test_rect();
        // Inside a bounded shape always hits; far outside never does.
        assert!(rect.hit((0.25, 0.35), 0.01));
        assert!(!rect.hit((0.8, 0.8), 0.01));
        // A point just outside the border hits within the tolerance.
        assert!(!rect.hit((0.06, 0.35), 0.01));
        assert!(rect.hit((0.06, 0.35), 0.05));
        // Lines hit by proximity to the segment, not the bounding box.
        let line = CanvasShape {
            kind: ShapeKind::Line,
            geometry: ShapeGeometry::Corners {
                from: (0.1, 0.5),
                to: (0.5, 0.5),
            },
            ..rect.clone()
        };
        assert!(line.hit((0.3, 0.52), 0.05));
        assert!(!line.hit((0.3, 0.8), 0.05));
        // Ink hits near any of its segments.
        let ink = CanvasShape {
            kind: ShapeKind::Ink,
            geometry: ShapeGeometry::Ink {
                points: vec![(0.1, 0.1), (0.5, 0.5)],
            },
            ..rect
        };
        assert!(ink.hit((0.29, 0.3), 0.03));
        assert!(!ink.hit((0.5, 0.1), 0.03));
    }

    #[test]
    fn invalid_shapes_are_refused_and_valid_ones_pass() {
        // Non-finite geometry is invalid.
        let nan = CanvasShape {
            geometry: ShapeGeometry::Corners {
                from: (0.1, f64::NAN),
                to: (0.4, 0.5),
            },
            ..test_rect()
        };
        assert!(!nan.is_valid());
        // Bounded shapes need real extent on both axes...
        let flat = CanvasShape {
            geometry: ShapeGeometry::Corners {
                from: (0.1, 0.5),
                to: (0.4, 0.5),
            },
            ..test_rect()
        };
        assert!(!flat.is_valid());
        // ...while lines accept single-axis extent.
        let line = CanvasShape {
            kind: ShapeKind::Line,
            ..flat
        };
        assert!(line.is_valid());
        // Ink needs at least two points and never more than the cap.
        let dot = CanvasShape {
            kind: ShapeKind::Ink,
            geometry: ShapeGeometry::Ink {
                points: vec![(0.1, 0.1)],
            },
            ..test_rect()
        };
        assert!(!dot.is_valid());
        let capped = CanvasShape {
            kind: ShapeKind::Ink,
            geometry: ShapeGeometry::Ink {
                points: (0..MAX_INK_POINTS)
                    .map(|i| (0.1 + i as f64 * MIN_INK_SPACING, 0.1))
                    .collect(),
            },
            ..test_rect()
        };
        assert!(capped.is_valid());
    }

    #[test]
    fn shapes_map_to_pdf_point_paths_across_rotations() {
        // A rectangle maps into the visible box, rotation-undone, as one
        // closed rect path.
        let paths = shape_paths_in_points(&test_rect(), LETTER, 0).unwrap();
        assert_eq!(paths.len(), 1);
        match &paths[0] {
            ShapePath::Rect { l, b, r, t } => {
                assert!((l - 0.1 * 612.).abs() < 1e-6);
                assert!((r - 0.4 * 612.).abs() < 1e-6);
                assert!((t - (1. - 0.2) * 792.).abs() < 1e-6);
                assert!((b - (1. - 0.5) * 792.).abs() < 1e-6);
            }
            other => panic!("rect path, got {other:?}"),
        }
        // A half-page square maps to the full half-page box, aspect
        // distortion included — squares are square on screen, not in
        // points, exactly like the crop selection.
        let square = CanvasShape {
            kind: ShapeKind::Square,
            geometry: ShapeGeometry::Corners {
                from: (0., 0.),
                to: (0.5, 0.5),
            },
            ..test_rect()
        };
        match &shape_paths_in_points(&square, LETTER, 0).unwrap()[0] {
            ShapePath::Rect { l, b, r, t } => {
                assert!((l - 0.).abs() < 1e-6 && (b - 396.).abs() < 1e-6);
                assert!((r - 306.).abs() < 1e-6 && (t - 792.).abs() < 1e-6);
            }
            other => panic!("rect path, got {other:?}"),
        }
        // A line maps to one open stroke; an arrow gains its two head
        // strokes; ink maps its point list.
        let line = CanvasShape {
            kind: ShapeKind::Line,
            geometry: ShapeGeometry::Corners {
                from: (0., 0.),
                to: (0.5, 0.),
            },
            ..test_rect()
        };
        match &shape_paths_in_points(&line, LETTER, 0).unwrap()[0] {
            ShapePath::Stroke { subpaths } => {
                assert_eq!(subpaths.len(), 1);
                assert_eq!(subpaths[0].len(), 2);
            }
            other => panic!("stroke path, got {other:?}"),
        }
        let arrow = CanvasShape {
            kind: ShapeKind::Arrow,
            geometry: ShapeGeometry::Corners {
                from: (0., 0.),
                to: (0.5, 0.),
            },
            ..test_rect()
        };
        match &shape_paths_in_points(&arrow, LETTER, 0).unwrap()[0] {
            ShapePath::Stroke { subpaths } => {
                assert_eq!(subpaths.len(), 3, "shaft plus two head strokes");
            }
            other => panic!("stroke path, got {other:?}"),
        }
        let ink = CanvasShape {
            kind: ShapeKind::Ink,
            geometry: ShapeGeometry::Ink {
                points: vec![(0., 0.), (0.5, 0.), (0.5, 0.5)],
            },
            ..test_rect()
        };
        match &shape_paths_in_points(&ink, LETTER, 0).unwrap()[0] {
            ShapePath::Stroke { subpaths } => {
                assert_eq!(subpaths.len(), 1);
                assert_eq!(subpaths[0].len(), 3);
            }
            other => panic!("stroke path, got {other:?}"),
        }
        // A quarter-rotated page swaps the axes exactly like the markup
        // quads do.
        let rotated = shape_paths_in_points(&test_rect(), LETTER, 1).unwrap();
        match &rotated[0] {
            ShapePath::Rect { l, b, r, t } => {
                assert!((l - 0.2 * 612.).abs() < 1e-3);
                assert!((r - 0.5 * 612.).abs() < 1e-3);
                assert!((t - 0.4 * 792.).abs() < 1e-3);
                assert!((b - 0.1 * 792.).abs() < 1e-3);
            }
            other => panic!("rect path, got {other:?}"),
        }
        // Degenerate page boxes refuse honestly.
        assert!(shape_paths_in_points(&test_rect(), (0., 0., 0., 0.), 0).is_none());
        assert!(shape_paths_in_points(&test_rect(), (f64::NAN, 0., 1., 1.), 0).is_none());
    }

    #[test]
    fn oval_paths_center_an_ellipse_on_the_bounds() {
        let oval = CanvasShape {
            kind: ShapeKind::Oval,
            geometry: ShapeGeometry::Corners {
                from: (0., 0.),
                to: (0.5, 1.),
            },
            ..test_rect()
        };
        match &shape_paths_in_points(&oval, LETTER, 0).unwrap()[0] {
            ShapePath::Ellipse { cx, cy, rx, ry } => {
                assert!((cx - 0.25 * 612.).abs() < 1e-6);
                assert!((cy - 0.5 * 792.).abs() < 1e-6);
                assert!((rx - 0.25 * 612.).abs() < 1e-6);
                assert!((ry - 0.5 * 792.).abs() < 1e-6);
            }
            other => panic!("ellipse path, got {other:?}"),
        }
    }
}
