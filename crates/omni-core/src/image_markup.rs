//! Image markup (#454): the markup objects the image viewer places over a
//! photo or screenshot, the session edits that record them, and the
//! full-resolution compositing that bakes them into a save or export.
//!
//! This is the image side of the shared markup vocabulary: every primitive
//! is a [`crate::pdf_markup::CanvasShape`], the same model with the same
//! move, resize, hit and outline algebra the PDF canvas uses. Only placed
//! signatures are separate.
//! Signatures place from the encrypted [`crate::signature_store`] library:
//! the store stays the only storage; a placement snapshots the content it
//! renders (like a [`crate::image_edit::ImageEditOp::ClearSelection`]
//! snapshot) so undo/redo replays exactly and a deleted library entry
//! keeps baking into already-placed copies.
//!
//! Everything is GPUI-free and pdfium-free. Geometry lives in normalized
//! image space (`0.0..=1.0`, `y` from the top) — the same space the PDF
//! shapes use — so the same values composite crisply at any raster size,
//! full resolution included, without ever holding a second full-size
//! buffer per op: compositing draws every item in one pass over the
//! session's folded pixels.

use crate::pdf_markup::{
    CanvasShape, DEFAULT_COLOR, MarkupColor, SHAPE_STROKE_POINTS, ShapeGeometry, ShapeKind,
    ShapeStyle, TEXT_LINE_HEIGHT, TEXT_PADDING, bubble_points, star_points, wrap_text,
};
use crate::pdf_signature::SignatureContent;

/// The marker stroke width, in pixels, for a canvas of `(w, h)`: a small
/// fraction of the shorter side, clamped so strokes stay visible on tiny
/// images and proportionate on 50-megapixel ones.
pub fn stroke_width_px(w: u32, h: u32) -> f64 {
    (f64::from(w.min(h).max(1)) * 0.005)
        .round()
        .clamp(2.0, 24.0)
}

pub use crate::pdf_markup::{LOUPE_MAGNIFICATION, MIN_POLY_POINTS};

/// The most markup items one image session carries, so a runaway
/// place-loop cannot bloat the op history or the composite pass.
pub const MAX_MARKUP_ITEMS: usize = 256;

/// The longest free-text callout accepted.
pub const MAX_CALLOUT_CHARS: usize = 256;

/// The smallest normalized extent a box-shaped item (text callout, loupe,
/// signature placement) accepts; a smaller drag is a click, not an item.
pub const MIN_BOX_EXTENT: f64 = 0.02;

/// One markup object over an image, in normalized image space.
#[derive(Clone, Debug, PartialEq)]
pub enum MarkupItem {
    /// A shared canvas primitive.
    Shape(CanvasShape),
    /// A placed signature: which library entry it came from (`id`), where
    /// it sits, and the content snapshot it renders (ink strokes or typed
    /// text — the store's own vocabulary, never a copy of it).
    Signature {
        id: String,
        color: MarkupColor,
        rect: (f64, f64, f64, f64),
        content: SignatureContent,
    },
}

// Every coordinate enters through clamped constructors or drag helpers and
// never compares NaNs, like `CanvasShape` and `SignaturePlacement`.
impl Eq for MarkupItem {}

fn finite_rect(rect: (f64, f64, f64, f64)) -> bool {
    rect.0.is_finite() && rect.1.is_finite() && rect.2.is_finite() && rect.3.is_finite()
}

/// Whether `rect` — `(x, y, w, h)` — covers at least [`MIN_BOX_EXTENT`]
/// on both axes inside the page.
fn box_is_valid(rect: (f64, f64, f64, f64)) -> bool {
    finite_rect(rect) && rect.2 >= MIN_BOX_EXTENT && rect.3 >= MIN_BOX_EXTENT
}

/// The `CanvasShape` rectangle whose corners are `rect`, so the box-shaped
/// items reuse the shared move/resize algebra instead of re-deriving it.
fn rect_shape(rect: (f64, f64, f64, f64)) -> CanvasShape {
    let (x, y, w, h) = rect;
    CanvasShape {
        style: ShapeStyle::default(),
        text: String::new(),
        kind: ShapeKind::Rectangle,
        color: DEFAULT_COLOR,
        geometry: ShapeGeometry::Corners {
            from: (x, y),
            to: (x + w, y + h),
        },
    }
}

/// The `(x, y, w, h)` box of a `CanvasShape` rectangle's corners.
fn rect_of(shape: &CanvasShape) -> (f64, f64, f64, f64) {
    let (x, y, w, h) = shape.bounds();
    (x, y, w, h)
}

fn clamp_point(p: (f64, f64)) -> Option<(f64, f64)> {
    (p.0.is_finite() && p.1.is_finite()).then(|| (p.0.clamp(0., 1.), p.1.clamp(0., 1.)))
}

/// A box-shaped primitive over `rect`.
fn boxed(
    kind: ShapeKind,
    color: MarkupColor,
    rect: (f64, f64, f64, f64),
    fill: bool,
) -> CanvasShape {
    let mut style = ShapeStyle::for_kind(kind);
    style.fill = fill.then_some(color);
    CanvasShape {
        style,
        color,
        kind,
        ..rect_shape(rect)
    }
}

impl MarkupItem {
    // --- Constructors ---

    /// A star inscribed in `rect`. `None` for a non-finite or
    /// sub-minimum box.
    pub fn star(color: MarkupColor, rect: (f64, f64, f64, f64)) -> Option<Self> {
        box_is_valid(rect).then(|| Self::Shape(boxed(ShapeKind::Star, color, rect, true)))
    }

    /// A speech bubble filling `rect`.
    pub fn bubble(color: MarkupColor, rect: (f64, f64, f64, f64)) -> Option<Self> {
        box_is_valid(rect).then(|| Self::Shape(boxed(ShapeKind::Bubble, color, rect, true)))
    }

    /// A loupe ringed in `color`, circle inscribed in `rect`.
    pub fn loupe(color: MarkupColor, rect: (f64, f64, f64, f64)) -> Option<Self> {
        box_is_valid(rect).then(|| Self::Shape(boxed(ShapeKind::Loupe, color, rect, false)))
    }

    /// A text callout with `text` inside `rect`. Empty or over-length
    /// text is refused: a callout carries words.
    pub fn text(color: MarkupColor, rect: (f64, f64, f64, f64), text: &str) -> Option<Self> {
        let chars = text.chars().count();
        (box_is_valid(rect) && !text.is_empty() && chars <= MAX_CALLOUT_CHARS).then(|| {
            Self::Shape(CanvasShape {
                text: text.to_owned(),
                ..boxed(ShapeKind::Text, color, rect, false)
            })
        })
    }

    /// A signature placement. `None` for a non-finite or sub-minimum box;
    /// the id and content come straight from the shared library entry.
    pub fn signature(
        id: String,
        color: MarkupColor,
        rect: (f64, f64, f64, f64),
        content: SignatureContent,
    ) -> Option<Self> {
        box_is_valid(rect).then(|| Self::Signature {
            id,
            color,
            rect,
            content,
        })
    }

    /// A closed polygon through `points`. `None` for fewer than
    /// [`MIN_POLY_POINTS`] finite points; points clamp into the page.
    pub fn polygon(color: MarkupColor, points: Vec<(f64, f64)>) -> Option<Self> {
        if points.len() < MIN_POLY_POINTS || points.len() > crate::pdf_markup::MAX_INK_POINTS {
            return None;
        }
        let points: Option<Vec<(f64, f64)>> = points.iter().map(|&p| clamp_point(p)).collect();
        points.map(|points| {
            Self::Shape(CanvasShape {
                kind: ShapeKind::Polygon,
                color,
                geometry: ShapeGeometry::Ink { points },
                style: ShapeStyle {
                    fill: Some(color),
                    ..ShapeStyle::default()
                },
                text: String::new(),
            })
        })
    }

    // --- Geometry: bounds, move, resize, hit ---

    /// The normalized bounds box covering the whole item.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        match self {
            Self::Shape(shape) => shape.bounds(),
            Self::Signature { rect, .. } => *rect,
        }
    }

    /// The item translated by `(dx, dy)`, clamped so its bounds stay
    /// inside the image.
    #[must_use]
    pub fn moved(&self, dx: f64, dy: f64) -> MarkupItem {
        match self {
            Self::Shape(shape) => Self::Shape(shape.moved(dx, dy)),
            Self::Signature { rect, .. } => {
                self.with_rect(rect_of(&rect_shape(*rect).moved(dx, dy)))
            }
        }
    }

    /// Drag the bounds corner `handle` (`0` top-left … `3` bottom-right);
    /// the opposite corner stays fixed. `None` when the drag collapses
    /// below the minimum extent, which the caller surfaces as "keep the
    /// old geometry".
    #[must_use]
    pub fn resized(&self, handle: usize, to: (f64, f64)) -> Option<MarkupItem> {
        let point = clamp_point(to)?;
        match self {
            Self::Shape(shape) => {
                let resized = shape.resized(handle, point);
                let boxy = matches!(
                    shape.kind,
                    ShapeKind::Star | ShapeKind::Bubble | ShapeKind::Text | ShapeKind::Loupe
                );
                (!boxy || box_is_valid(resized.bounds())).then_some(Self::Shape(resized))
            }
            Self::Signature { rect, .. } => {
                let item = self.with_rect(rect_of(&rect_shape(*rect).resized(handle, point)));
                box_is_valid(item.bounds()).then_some(item)
            }
        }
    }

    /// Whether a press at `point` lands on this item, within `tolerance`
    /// (normalized units).
    pub fn hit(&self, point: (f64, f64), tolerance: f64) -> bool {
        match self {
            Self::Shape(shape) => shape.hit(point, tolerance),
            Self::Signature { rect, .. } => rect_shape(*rect).hit(point, tolerance),
        }
    }

    // --- Restyle ---

    /// The item with every paint color swapped for `color`. A signature's
    /// stroke color is its placement's own, not the library's.
    #[must_use]
    pub fn recolored(&self, color: MarkupColor) -> MarkupItem {
        match self {
            Self::Shape(shape) => {
                let mut next = shape.clone();
                if next.style.fill == Some(next.color) {
                    next.style.fill = Some(color);
                }
                next.color = color;
                Self::Shape(next)
            }
            Self::Signature {
                id, rect, content, ..
            } => Self::Signature {
                id: id.clone(),
                color,
                rect: *rect,
                content: content.clone(),
            },
        }
    }

    /// The item with the next fill (none, then each palette color). `None`
    /// for kinds that have no interior.
    #[must_use]
    pub fn with_next_fill(&self) -> Option<MarkupItem> {
        self.restyled(
            |kind| !matches!(kind, ShapeKind::Line | ShapeKind::Arrow | ShapeKind::Ink),
            CanvasShape::with_next_fill,
        )
    }

    /// The item with the next line or border width.
    #[must_use]
    pub fn with_next_width(&self) -> Option<MarkupItem> {
        self.restyled(|_| true, CanvasShape::with_next_width)
    }

    /// The text callout with the next text size.
    #[must_use]
    pub fn with_next_font_size(&self) -> Option<MarkupItem> {
        self.restyled(
            |kind| kind == ShapeKind::Text,
            CanvasShape::with_next_font_size,
        )
    }

    /// A loupe's ring is fixed and a signature has no style of its own.
    fn restyled(
        &self,
        applies: impl Fn(ShapeKind) -> bool,
        change: impl Fn(&CanvasShape) -> CanvasShape,
    ) -> Option<MarkupItem> {
        match self {
            Self::Shape(shape) if shape.kind != ShapeKind::Loupe && applies(shape.kind) => {
                Some(Self::Shape(change(shape)))
            }
            _ => None,
        }
    }

    /// The text callout's new text. `None` for anything [`Self::text`]
    /// would refuse, or for a non-text item.
    pub fn with_text(&self, text: &str) -> Option<MarkupItem> {
        match self {
            Self::Shape(shape) if shape.kind == ShapeKind::Text => {
                (!text.is_empty() && text.chars().count() <= MAX_CALLOUT_CHARS).then(|| {
                    Self::Shape(CanvasShape {
                        text: text.to_owned(),
                        ..shape.clone()
                    })
                })
            }
            _ => None,
        }
    }

    /// A signature over a new bounds box.
    fn with_rect(&self, rect: (f64, f64, f64, f64)) -> MarkupItem {
        match self {
            Self::Signature {
                id, color, content, ..
            } => Self::Signature {
                id: id.clone(),
                color: *color,
                rect,
                content: content.clone(),
            },
            Self::Shape(_) => unreachable!("shapes map their own geometry"),
        }
    }

    /// Whether the item is drawable: finite, in-page geometry of a real
    /// extent. Text callouts also need their words.
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Shape(shape) => shape.is_valid(),
            Self::Signature { rect, .. } => box_is_valid(*rect),
        }
    }
}

/// Squared distance from `p` to the segment `a`–`b`, shared with the
/// PDF shape model's hit test through [`CanvasShape`] where possible;
/// polygons need it directly here.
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

// --- Full-resolution compositing ---
//
// One pass over the item list draws everything onto the session's folded
// pixels — no intermediate full-size buffer is ever allocated, so markup
// over a 50-megapixel image costs only the strokes themselves.

use image::{Rgba, RgbaImage};

/// Draw every item onto `canvas` at the raster's own resolution, in list
/// order. Coordinates outside the canvas (a crop remap artifact) clip at
/// the edges rather than panicking or deforming.
pub fn composite(canvas: &mut RgbaImage, items: &[MarkupItem]) {
    let (w, h) = canvas.dimensions();
    let stroke = stroke_width_px(w, h);
    for item in items {
        match item {
            MarkupItem::Shape(shape) => composite_shape(
                canvas,
                shape,
                stroke * f64::from(shape.style.width) / SHAPE_STROKE_POINTS,
            ),
            MarkupItem::Signature {
                color,
                rect,
                content,
                ..
            } => match content {
                SignatureContent::Ink { strokes, .. } => {
                    let (rx, ry, rw, rh) = map_rect(*rect, w, h);
                    for stroke_path in strokes {
                        let points: Vec<(f64, f64)> = stroke_path
                            .iter()
                            .map(|&(sx, sy)| (rx + sx * rw, ry + (1. - sy) * rh))
                            .collect();
                        stroke_polyline(canvas, &points, false, *color, stroke);
                    }
                }
                SignatureContent::Typed { text, .. } => {
                    let (rx, ry, rw, rh) = map_rect(*rect, w, h);
                    draw_text(canvas, text, (rx, ry, rw, rh), *color, true);
                }
            },
        }
    }
}

/// The `(x, y, w, h)` pixel box of a normalized box.
fn map_rect(rect: (f64, f64, f64, f64), w: u32, h: u32) -> (f64, f64, f64, f64) {
    let (x, y, bw, bh) = rect;
    (
        x * f64::from(w),
        y * f64::from(h),
        bw * f64::from(w),
        bh * f64::from(h),
    )
}

fn paint(canvas: &mut RgbaImage, x: i64, y: i64, color: MarkupColor) {
    if x >= 0 && y >= 0 && (x as u32) < canvas.width() && (y as u32) < canvas.height() {
        canvas.put_pixel(x as u32, y as u32, Rgba([color.r, color.g, color.b, 255]));
    }
}

fn paint_coverage(canvas: &mut RgbaImage, x: i64, y: i64, color: MarkupColor, coverage: f32) {
    if !(0.0..=1.0).contains(&coverage) {
        return;
    }
    if x >= 0
        && y >= 0
        && (x as u32) < canvas.width()
        && (y as u32) < canvas.height()
        && coverage > 0.0
    {
        let px = canvas.get_pixel(x as u32, y as u32);
        let mix = |src: u8, paint_c: u8| {
            (f32::from(paint_c) * coverage + f32::from(src) * (1. - coverage)) as u8
        };
        let (r, g, b) = (
            mix(px[0], color.r),
            mix(px[1], color.g),
            mix(px[2], color.b),
        );
        canvas.put_pixel(x as u32, y as u32, Rgba([r, g, b, px[3].max(255)]));
    }
}

/// One thick stroke segment: every pixel within `stroke`/2 of the
/// segment paints.
fn stroke_segment(
    canvas: &mut RgbaImage,
    a: (f64, f64),
    b: (f64, f64),
    color: MarkupColor,
    stroke: f64,
) {
    let half = stroke / 2.;
    let (min_x, max_x) = (a.0.min(b.0) - half, a.0.max(b.0) + half);
    let (min_y, max_y) = (a.1.min(b.1) - half, a.1.max(b.1) + half);
    for y in (min_y.floor() as i64)..=(max_y.ceil() as i64) {
        for x in (min_x.floor() as i64)..=(max_x.ceil() as i64) {
            let p = (x as f64 + 0.5, y as f64 + 0.5);
            if segment_distance_sq(p, a, b) <= half * half {
                paint(canvas, x, y, color);
            }
        }
    }
}

fn stroke_polyline(
    canvas: &mut RgbaImage,
    points: &[(f64, f64)],
    close: bool,
    color: MarkupColor,
    stroke: f64,
) {
    for pair in points.windows(2) {
        stroke_segment(canvas, pair[0], pair[1], color, stroke);
    }
    if close && points.len() > 2 {
        stroke_segment(canvas, points[points.len() - 1], points[0], color, stroke);
    }
}

/// Scanline even-odd fill of a pixel-space polygon.
fn fill_polygon(canvas: &mut RgbaImage, points: &[(f64, f64)], color: MarkupColor) {
    if points.len() < 3 {
        return;
    }
    let min_y = points.iter().fold(f64::INFINITY, |m, p| m.min(p.1));
    let max_y = points.iter().fold(f64::NEG_INFINITY, |m, p| m.max(p.1));
    for row in (min_y.floor() as i64)..=(max_y.ceil() as i64) {
        let y = row as f64 + 0.5;
        // X intersections of the row with every edge.
        let mut crossings: Vec<f64> = Vec::new();
        let n = points.len();
        for i in 0..n {
            let (x0, y0) = points[i];
            let (x1, y1) = points[(i + 1) % n];
            if (y0 <= y && y1 > y) || (y1 <= y && y0 > y) {
                crossings.push(x0 + (y - y0) / (y1 - y0) * (x1 - x0));
            }
        }
        crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        for pair in crossings.chunks(2) {
            if pair.len() == 2 {
                let (x0, x1) = (pair[0].round() as i64, pair[1].round() as i64);
                for x in x0..=x1 {
                    paint(canvas, x, row, color);
                }
            }
        }
    }
}

fn composite_shape(canvas: &mut RgbaImage, shape: &CanvasShape, stroke: f64) {
    let (w, h) = canvas.dimensions();
    let px = |p: (f64, f64)| (p.0 * f64::from(w), p.1 * f64::from(h));
    // The closed outline of a shape, in pixels.
    let traced = |points: Vec<(f64, f64)>| points.into_iter().map(px).collect::<Vec<_>>();
    let outlined = |canvas: &mut RgbaImage, points: Vec<(f64, f64)>| {
        if let Some(fill) = shape.style.fill {
            fill_polygon(canvas, &points, fill);
        }
        if stroke > 0. {
            stroke_polyline(canvas, &points, true, shape.color, stroke);
        }
    };
    match &shape.geometry {
        ShapeGeometry::Corners { from, to } => {
            let (x0, y0) = px(*from);
            let (x1, y1) = px(*to);
            let (l, r, t, b) = (x0.min(x1), x0.max(x1), y0.min(y1), y0.max(y1));
            match shape.kind {
                ShapeKind::Star => outlined(canvas, traced(star_points(shape.bounds()))),
                ShapeKind::Bubble => outlined(canvas, traced(bubble_points(shape.bounds()))),
                ShapeKind::Loupe => {
                    composite_loupe(canvas, shape.bounds(), shape.color, LOUPE_MAGNIFICATION);
                }
                ShapeKind::Text => {
                    if shape.style.fill.is_some() || shape.style.width > 0 {
                        outlined(canvas, vec![(l, t), (r, t), (r, b), (l, b)]);
                    }
                    draw_callout(canvas, shape, map_rect(shape.bounds(), w, h));
                }
                ShapeKind::Line | ShapeKind::Arrow => {
                    stroke_segment(canvas, (x0, y0), (x1, y1), shape.color, stroke);
                    if shape.kind == ShapeKind::Arrow {
                        // Two head strokes at ±25°, length clamped like
                        // the PDF arrow's.
                        const HEAD_ANGLE: f64 = 25.0_f64.to_radians();
                        let length = (x1 - x0).hypot(y1 - y0);
                        let head = length.clamp(
                            crate::pdf_markup::ARROW_HEAD_MIN_POINTS * 2.,
                            crate::pdf_markup::ARROW_HEAD_MAX_POINTS * 3.,
                        );
                        let angle = (y1 - y0).atan2(x1 - x0);
                        for offset in [HEAD_ANGLE, -HEAD_ANGLE] {
                            let a = angle + std::f64::consts::PI + offset;
                            stroke_segment(
                                canvas,
                                (x1, y1),
                                (x1 + head * a.cos(), y1 + head * a.sin()),
                                shape.color,
                                stroke,
                            );
                        }
                    }
                }
                kind if kind.elliptical() => {
                    let (cx, cy) = ((l + r) / 2., (t + b) / 2.);
                    let (rx, ry) = ((r - l) / 2., (b - t) / 2.);
                    if rx <= 0. || ry <= 0. {
                        return;
                    }
                    if let Some(fill) = shape.style.fill {
                        for y in t.floor() as i64..=(b.ceil() as i64) {
                            for x in l.floor() as i64..=(r.ceil() as i64) {
                                let dx = (x as f64 + 0.5 - cx) / rx;
                                let dy = (y as f64 + 0.5 - cy) / ry;
                                if dx.hypot(dy) <= 1. {
                                    paint(canvas, x, y, fill);
                                }
                            }
                        }
                    }
                    let half = stroke / 2.;
                    for y in (t - stroke).floor() as i64..=((b + stroke).ceil() as i64) {
                        for x in (l - stroke).floor() as i64..=((r + stroke).ceil() as i64) {
                            let p = (x as f64 + 0.5, y as f64 + 0.5);
                            let dx = (p.0 - cx) / rx;
                            let dy = (p.1 - cy) / ry;
                            let d = dx.hypot(dy);
                            if ((d - 1.).abs() * rx.min(ry)) <= half {
                                paint(canvas, x, y, shape.color);
                            }
                        }
                    }
                }
                _ => outlined(canvas, vec![(l, t), (r, t), (r, b), (l, b)]),
            }
        }
        ShapeGeometry::Ink { points } => {
            let pixel_points: Vec<(f64, f64)> = points.iter().map(|&p| px(p)).collect();
            if shape.kind == ShapeKind::Polygon {
                outlined(canvas, pixel_points);
            } else {
                stroke_polyline(canvas, &pixel_points, false, shape.color, stroke);
            }
        }
    }
}

/// A callout's words at its own point size, wrapped like a PDF text box.
/// One "point" is the pixel length of the default stroke over its points,
/// so text and line widths scale with the raster together.
fn draw_callout(canvas: &mut RgbaImage, shape: &CanvasShape, rect: (f64, f64, f64, f64)) {
    let unit = stroke_width_px(canvas.width(), canvas.height()) / SHAPE_STROKE_POINTS;
    let size = f64::from(shape.style.font_size);
    let (x, y, w, h) = rect;
    let line_height = size * TEXT_LINE_HEIGHT * unit;
    let lines = wrap_text(&shape.text, w / unit, h / unit, shape.style.font_size);
    let pad = TEXT_PADDING * unit;
    for (index, line) in lines.iter().enumerate() {
        // `draw_text` sizes glyphs at 0.8 of the box it is given.
        let row = (
            x + pad,
            y + pad + line_height * index as f64,
            (w - 2. * pad).max(0.),
            size * unit / 0.8,
        );
        draw_text(canvas, line, row, shape.color, false);
    }
}

/// The loupe: the circle inscribed in `rect` shows the pixels under it at
/// `magnification`, ringed in `color`. Sampling reads the canvas as it
/// stands, so a loupe placed after other markup magnifies that markup too.
fn composite_loupe(
    canvas: &mut RgbaImage,
    rect: (f64, f64, f64, f64),
    color: MarkupColor,
    magnification: f64,
) {
    let (w, h) = canvas.dimensions();
    let (x, y, bw, bh) = map_rect(rect, w, h);
    let (cx, cy) = (x + bw / 2., y + bh / 2.);
    let radius = bw.min(bh) / 2.;
    if radius <= 0. {
        return;
    }
    // Snapshot the source region first so in-place writes never feed the
    // sampler; the region is bounded by the loupe's circle, never the
    // whole canvas.
    let stroke = stroke_width_px(w, h);
    let ring = radius + stroke / 2. + 1.;
    let (x0, y0) = (
        (cx - ring).floor().max(0.) as u32,
        (cy - ring).floor().max(0.) as u32,
    );
    let (x1, y1) = (
        ((cx + ring).ceil() as u32).min(w),
        ((cy + ring).ceil() as u32).min(h),
    );
    let source = image::imageops::crop_imm(canvas, x0, y0, x1 - x0, y1 - y0).to_image();
    let sample = |px: f64, py: f64| -> Option<Rgba<u8>> {
        let sx = px - f64::from(x0);
        let sy = py - f64::from(y0);
        let (sx, sy) = (sx.round() as u32, sy.round() as u32);
        (sx < source.width() && sy < source.height())
            .then(|| source.get_pixel(sx, sy))
            .copied()
    };
    for y in (cy - radius).floor() as i64..=((cy + radius).ceil() as i64) {
        for x in (cx - radius).floor() as i64..=((cx + radius).ceil() as i64) {
            let p = (x as f64 + 0.5, y as f64 + 0.5);
            let dist = (p.0 - cx).hypot(p.1 - cy);
            if dist <= radius {
                // Magnified: the pixel shows the source at center plus
                // the offset pulled back by the magnification.
                if let Some(rgba) = sample(
                    cx + (p.0 - cx) / magnification,
                    cy + (p.1 - cy) / magnification,
                ) {
                    canvas.put_pixel(x.max(0) as u32, y.max(0) as u32, rgba);
                }
            } else if dist <= radius + stroke {
                paint(canvas, x, y, color);
            }
        }
    }
}

/// The system font for callout and typed-signature text, loaded once.
/// `None` when this machine has none of the known system fonts (the text
/// then honestly renders nothing rather than panicking).
pub(crate) fn system_font() -> Option<&'static ab_glyph::FontVec> {
    static FONT: std::sync::OnceLock<Option<&'static ab_glyph::FontVec>> =
        std::sync::OnceLock::new();
    *FONT.get_or_init(|| {
        let candidates = [
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ];
        for path in candidates {
            if let Ok(bytes) = std::fs::read(path) {
                // Collections (.ttc) take face index 0; plain faces ignore it.
                if let Ok(font) = ab_glyph::FontVec::try_from_vec_and_index(bytes, 0) {
                    return Some(&*Box::leak(Box::new(font)));
                }
            }
        }
        None
    })
}

/// Draw `text` inside the pixel-space `rect`: sized to fit the box
/// height, clipped to it. Typed signatures center; callouts align left.
/// Returns whether any glyph painted.
pub(crate) fn draw_text(
    canvas: &mut RgbaImage,
    text: &str,
    rect: (f64, f64, f64, f64),
    color: MarkupColor,
    center: bool,
) -> bool {
    use ab_glyph::{Font as _, PxScale, ScaleFont as _};
    let Some(font) = system_font() else {
        return false;
    };
    let (rx, ry, rw, rh) = rect;
    if rw <= 1. || rh <= 1. {
        return false;
    }
    let scale = PxScale::from(((rh * 0.8) as f32).max(6.0));
    let scaled = font.as_scaled(scale);
    // Measure first so centered text starts where centering says.
    let width: f32 = text
        .chars()
        .filter(|&ch| font.glyph_id(ch) != ab_glyph::GlyphId(0))
        .map(|ch| scaled.h_advance(font.glyph_id(ch)))
        .sum();
    let mut x = if center {
        (rx + (rw - f64::from(width)) / 2.).max(rx)
    } else {
        rx
    };
    // Vertically centered on the box through the font's ascent/descent.
    let baseline =
        ry + (rh - f64::from(scaled.ascent() - scaled.descent())) / 2. + f64::from(scaled.ascent());
    let mut painted = false;
    for ch in text.chars() {
        let id = font.glyph_id(ch);
        if id == ab_glyph::GlyphId(0) {
            continue;
        }
        let glyph = id.with_scale_and_position(scale, ab_glyph::point(x as f32, baseline as f32));
        x += f64::from(scaled.h_advance(id));
        let Some(outlined) = font.outline_glyph(glyph) else {
            continue;
        };
        let bounds = outlined.px_bounds();
        outlined.draw(|gx, gy, coverage| {
            let px = bounds.min.x as i64 + i64::from(gx);
            let py = bounds.min.y as i64 + i64::from(gy);
            // Clip to the callout box.
            if (px as f64) >= rx
                && (px as f64) < rx + rw
                && (py as f64) >= ry
                && (py as f64) < ry + rh
            {
                paint_coverage(canvas, px, py, color, coverage);
                painted = true;
            }
        });
    }
    painted
}

// --- Session transforms: what a turn/flip or crop does to placed items ---

/// Map one normalized point through `quarters` of clockwise turn: the
/// exact coordinate algebra a [`crate::image_view::ViewOrientation`]
/// turn applies to pixels, expressed on the unit square.
fn turn_point(p: (f64, f64), quarters: u8) -> (f64, f64) {
    match quarters % 4 {
        1 => (1. - p.1, p.0), // CW
        2 => (1. - p.0, 1. - p.1),
        3 => (p.1, 1. - p.0), // CCW
        _ => p,
    }
}

fn flip_point(p: (f64, f64), horizontal: bool) -> (f64, f64) {
    if horizontal {
        (1. - p.0, p.1)
    } else {
        (p.0, 1. - p.1)
    }
}

/// The items after a crop of `crop` — the normalized `(x, y, w, h)` cut
/// against the canvas the items were placed on. Coordinates remap without
/// clamping: an item straddling the crop edge keeps its true geometry and
/// the composite pass simply clips it at the raster edge, the way cropping
/// a screenshot cuts a drawn arrow but never bends it. A degenerate crop
/// box returns the items unchanged.
#[must_use]
pub fn crop_items(items: &[MarkupItem], crop: (f64, f64, f64, f64)) -> Vec<MarkupItem> {
    let (ox, oy, w, h) = crop;
    if !(w.is_finite() && h.is_finite()) || w <= f64::EPSILON || h <= f64::EPSILON {
        return items.to_vec();
    }
    let map = |p: (f64, f64)| ((p.0 - ox) / w, (p.1 - oy) / h);
    items.iter().map(|item| item.mapped(map)).collect()
}

impl MarkupItem {
    /// The item through a per-point mapping. A signature maps its two
    /// corners, so a quarter turn swaps its box axes like the pixels'.
    fn mapped(&self, map: impl Fn((f64, f64)) -> (f64, f64)) -> MarkupItem {
        match self {
            Self::Shape(shape) => Self::Shape(shape.mapped(map)),
            Self::Signature { rect, .. } => {
                let (x, y, w, h) = *rect;
                let (a, b) = (map((x, y)), map((x + w, y + h)));
                self.with_rect((
                    a.0.min(b.0),
                    a.1.min(b.1),
                    (a.0 - b.0).abs(),
                    (a.1 - b.1).abs(),
                ))
            }
        }
    }

    /// The item mapped through `quarters` of clockwise turn.
    #[must_use]
    pub fn turned(&self, quarters: u8) -> MarkupItem {
        self.mapped(|p| turn_point(p, quarters))
    }

    /// The item mirrored: horizontally when `horizontal`, else vertically.
    #[must_use]
    pub fn flipped(&self, horizontal: bool) -> MarkupItem {
        self.mapped(|p| flip_point(p, horizontal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_markup::{MIN_INK_SPACING, ShapeDraft, ShapeGeometry, ShapeKind};

    fn rect_item() -> MarkupItem {
        MarkupItem::star(DEFAULT_COLOR, (0.1, 0.2, 0.3, 0.3)).unwrap()
    }

    /// Box equality within float noise.
    fn approx_box(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9
            && (a.1 - b.1).abs() < 1e-9
            && (a.2 - b.2).abs() < 1e-9
            && (a.3 - b.3).abs() < 1e-9
    }

    #[test]
    fn box_items_refuse_degenerate_and_non_finite_boxes() {
        assert!(MarkupItem::star(DEFAULT_COLOR, (0.1, 0.1, 0.005, 0.3)).is_none());
        assert!(MarkupItem::bubble(DEFAULT_COLOR, (0.1, 0.1, f64::NAN, 0.3)).is_none());
        assert!(MarkupItem::loupe(DEFAULT_COLOR, (0.1, 0.1, 0.3, -1.)).is_none());
        assert!(MarkupItem::text(DEFAULT_COLOR, (0.1, 0.1, 0.3, 0.3), "").is_none());
        let long = "x".repeat(MAX_CALLOUT_CHARS + 1);
        assert!(MarkupItem::text(DEFAULT_COLOR, (0.1, 0.1, 0.3, 0.3), &long).is_none());
        assert!(
            MarkupItem::text(DEFAULT_COLOR, (0.1, 0.1, 0.3, 0.3), "call").is_some(),
            "a real callout carries its words"
        );
    }

    #[test]
    fn polygon_needs_three_finite_points() {
        assert!(MarkupItem::polygon(DEFAULT_COLOR, vec![(0., 0.), (0.5, 0.5)]).is_none());
        assert!(
            MarkupItem::polygon(DEFAULT_COLOR, vec![(0., 0.), (0.5, 0.), (f64::NAN, 1.)]).is_none()
        );
        let tri =
            MarkupItem::polygon(DEFAULT_COLOR, vec![(0.1, 0.1), (0.5, 0.1), (0.3, 0.6)]).unwrap();
        let (x, y, w, h) = tri.bounds();
        assert!((x - 0.1).abs() < 1e-9 && (y - 0.1).abs() < 1e-9);
        assert!((w - 0.4).abs() < 1e-9 && (h - 0.5).abs() < 1e-9);
    }

    #[test]
    fn box_moves_and_resizes_delegate_to_the_shared_shape_algebra() {
        // Moving clamps at the image edge, exactly like a PDF shape.
        let corner = MarkupItem::star(DEFAULT_COLOR, (0.8, 0.8, 0.1, 0.1)).unwrap();
        let moved = corner.moved(0.5, 0.5);
        assert!(approx_box(moved.bounds(), (0.9, 0.9, 0.1, 0.1)));
        // Resizing keeps the opposite corner fixed; collapsing below the
        // minimum extent is refused.
        let item = rect_item();
        let resized = item.resized(3, (0.9, 0.9)).unwrap();
        assert_eq!(resized.bounds(), (0.1, 0.2, 0.8, 0.7));
        assert!(item.resized(3, (0.12, 0.22)).is_none());
        assert!(item.resized(0, (f64::NAN, 0.)).is_none());
        // The move algebra is literally the same code: a CanvasShape moved
        // by the same delta lands on the same box.
        let shape = CanvasShape {
            kind: ShapeKind::Rectangle,
            color: DEFAULT_COLOR,
            geometry: ShapeGeometry::Corners {
                from: (0.1, 0.2),
                to: (0.4, 0.5),
            },
            style: Default::default(),
            text: Default::default(),
        };
        assert_eq!(
            MarkupItem::Shape(shape.clone()).moved(0.2, -0.1).bounds(),
            shape.moved(0.2, -0.1).bounds()
        );
    }

    #[test]
    fn polygon_scales_about_the_fixed_corner_on_resize() {
        let tri =
            MarkupItem::polygon(DEFAULT_COLOR, vec![(0.2, 0.2), (0.4, 0.2), (0.3, 0.4)]).unwrap();
        let resized = tri.resized(3, (0.6, 0.6)).unwrap();
        match &resized {
            MarkupItem::Shape(CanvasShape {
                geometry: ShapeGeometry::Ink { points },
                ..
            }) => {
                // The fixed corner (bounds top-left 0.2, 0.2) stays.
                assert_eq!(points[0], (0.2, 0.2));
                // The far corner doubles.
                assert!((points[1].0 - 0.6).abs() < 1e-9);
            }
            other => panic!("polygon expected, got {other:?}"),
        }
    }

    #[test]
    fn hit_testing_accepts_interiors_strokes_and_star_boxes() {
        let item = rect_item();
        assert!(item.hit((0.25, 0.35), 0.01));
        assert!(!item.hit((0.8, 0.8), 0.01));
        // Polygons hit inside and along their edges, not far away.
        let tri =
            MarkupItem::polygon(DEFAULT_COLOR, vec![(0.1, 0.1), (0.5, 0.1), (0.3, 0.5)]).unwrap();
        assert!(tri.hit((0.3, 0.2), 0.01), "inside the triangle");
        assert!(!tri.hit((0.9, 0.9), 0.01));
        // Shapes reuse the CanvasShape hit test verbatim.
        let line = CanvasShape {
            kind: ShapeKind::Line,
            color: DEFAULT_COLOR,
            geometry: ShapeGeometry::Corners {
                from: (0.1, 0.5),
                to: (0.5, 0.5),
            },
            style: Default::default(),
            text: Default::default(),
        };
        assert!(MarkupItem::Shape(line.clone()).hit((0.3, 0.52), 0.05));
        assert_eq!(MarkupItem::Shape(line).hit((0.3, 0.8), 0.05), false);
    }

    #[test]
    fn recolor_swaps_every_paint_and_keeps_the_geometry() {
        let green = crate::pdf_markup::PALETTE[1];
        let star = rect_item().recolored(green);
        match &star {
            MarkupItem::Shape(shape) => {
                assert_eq!(shape.color, green);
                assert_eq!(shape.style.fill, Some(green));
                let (x, y, w, h) = shape.bounds();
                assert!((x - 0.1).abs() + (y - 0.2).abs() < 1e-9);
                assert!((w - 0.3).abs() + (h - 0.3).abs() < 1e-9);
            }
            other => panic!("star expected, got {other:?}"),
        }
        let text = MarkupItem::text(DEFAULT_COLOR, (0.1, 0.1, 0.3, 0.2), "hi")
            .unwrap()
            .recolored(green);
        match &text {
            MarkupItem::Shape(shape) => {
                assert_eq!(shape.color, green);
                assert_eq!(shape.text, "hi");
            }
            other => panic!("text expected, got {other:?}"),
        }
    }

    #[test]
    fn text_edits_only_apply_to_text_items() {
        let text = MarkupItem::text(DEFAULT_COLOR, (0.1, 0.1, 0.3, 0.2), "hi").unwrap();
        let edited = text.with_text("changed").unwrap();
        match &edited {
            MarkupItem::Shape(shape) => assert_eq!(shape.text, "changed"),
            other => panic!("text expected, got {other:?}"),
        }
        assert!(text.with_text("").is_none());
        assert!(rect_item().with_text("nope").is_none());
    }

    #[test]
    fn turns_map_points_like_the_view_orientation_does() {
        // A quarter turn CW sends (x, y) to (1-y, x): verify the anchor
        // property on the corners and the composition law.
        for (x, y) in [(0., 0.), (0.3, 0.7), (1., 1.), (0., 1.), (1., 0.)] {
            // Two CW turns equal one 180°.
            let twice = turn_point(turn_point((x, y), 1), 1);
            let half = turn_point((x, y), 2);
            assert!((twice.0 - half.0).abs() < 1e-9 && (twice.1 - half.1).abs() < 1e-9);
            // Three CW turns equal one CCW.
            let thrice = turn_point(turn_point(turn_point((x, y), 1), 1), 1);
            let ccw = turn_point((x, y), 3);
            assert!((thrice.0 - ccw.0).abs() < 1e-9 && (thrice.1 - ccw.1).abs() < 1e-9);
        }
        // Flip H then Flip V equals a 180° turn.
        let flipped = flip_point(flip_point((0.3, 0.7), true), false);
        let turned = turn_point((0.3, 0.7), 2);
        assert!((flipped.0 - turned.0).abs() < 1e-9 && (flipped.1 - turned.1).abs() < 1e-9);
    }

    // --- Composite: markup bakes into pixels at any raster size ---

    const C: MarkupColor = crate::pdf_markup::PALETTE[2]; // blue

    #[test]
    fn stroke_width_scales_and_clamps() {
        assert_eq!(stroke_width_px(4000, 3000), 15.0);
        assert_eq!(
            stroke_width_px(200, 100),
            2.0,
            "the floor holds on small images"
        );
        assert_eq!(
            stroke_width_px(10000, 10000),
            24.0,
            "the cap holds on huge ones"
        );
    }

    #[test]
    fn rectangle_outlines_land_at_full_resolution() {
        // A 100x100 canvas: the rect (0.1..0.4, 0.1..0.4) outlines at
        // 10..40 px. Stroke floor 2px, so the border sits at 10..12 px.
        let mut canvas = image::RgbaImage::new(100, 100);
        let rect = CanvasShape {
            kind: ShapeKind::Rectangle,
            color: C,
            geometry: ShapeGeometry::Corners {
                from: (0.1, 0.1),
                to: (0.4, 0.4),
            },
            style: Default::default(),
            text: Default::default(),
        };
        composite(&mut canvas, &[MarkupItem::Shape(rect)]);
        let stroke = stroke_width_px(100, 100); // 2.0
        let _ = stroke;
        // The centered stroke covers the border line's own pixels and the
        // one left of it: x 9 and 10 at mid height, nothing inside.
        assert_eq!(canvas.get_pixel(9, 25).0[..3], [C.r, C.g, C.b]);
        assert_eq!(canvas.get_pixel(10, 25).0[..3], [C.r, C.g, C.b]);
        assert_ne!(canvas.get_pixel(11, 25).0[..3], [C.r, C.g, C.b]);
        assert_ne!(canvas.get_pixel(20, 25).0[..3], [C.r, C.g, C.b]);
        // Outside never painted.
        assert_ne!(canvas.get_pixel(50, 50).0[..3], [C.r, C.g, C.b]);
    }

    #[test]
    fn ellipse_arrows_and_ink_paint_their_pixels() {
        let mut canvas = image::RgbaImage::new(100, 100);
        let oval = CanvasShape {
            kind: ShapeKind::Oval,
            color: C,
            geometry: ShapeGeometry::Corners {
                from: (0.0, 0.0),
                to: (0.6, 0.6),
            },
            style: Default::default(),
            text: Default::default(),
        };
        // Arrow from (0.7,0.1) to (0.95,0.1): the shaft's midpoint paints.
        let arrow = CanvasShape {
            kind: ShapeKind::Arrow,
            color: C,
            geometry: ShapeGeometry::Corners {
                from: (0.7, 0.1),
                to: (0.95, 0.1),
            },
            style: Default::default(),
            text: Default::default(),
        };
        let ink = CanvasShape {
            kind: ShapeKind::Ink,
            color: C,
            geometry: ShapeGeometry::Ink {
                points: vec![(0.1, 0.9), (0.3, 0.9), (0.5, 0.9)],
            },
            style: Default::default(),
            text: Default::default(),
        };
        composite(
            &mut canvas,
            &[
                MarkupItem::Shape(oval),
                MarkupItem::Shape(arrow),
                MarkupItem::Shape(ink),
            ],
        );
        // Oval's rightmost ring point: cx=30, rx=30 → x≈60, y=30.
        assert_eq!(canvas.get_pixel(59, 30).0[..3], [C.r, C.g, C.b]);
        // Arrow shaft midpoint at (82, 10).
        assert_eq!(canvas.get_pixel(82, 10).0[..3], [C.r, C.g, C.b]);
        // Ink stroke at (30, 90).
        assert_eq!(canvas.get_pixel(30, 90).0[..3], [C.r, C.g, C.b]);
        // The head strokes run back at ±25° from the tip: a pixel part
        // way along the upper head stroke paints, wider than the shaft.
        assert_eq!(canvas.get_pixel(84, 4).0[..3], [C.r, C.g, C.b]);
    }

    #[test]
    fn polygon_star_and_bubble_fill_their_interiors() {
        let mut canvas = image::RgbaImage::new(100, 100);
        let tri = MarkupItem::polygon(C, vec![(0.1, 0.1), (0.5, 0.1), (0.3, 0.5)]).unwrap();
        let star = MarkupItem::star(C, (0.6, 0.0, 0.35, 0.35)).unwrap();
        let bubble = MarkupItem::bubble(C, (0.1, 0.6, 0.3, 0.3)).unwrap();
        composite(&mut canvas, &[tri, star, bubble]);
        // Triangle interior.
        assert_eq!(canvas.get_pixel(30, 15).0[..3], [C.r, C.g, C.b]);
        // Star's center pentagon (well inside the inner radius).
        assert_eq!(canvas.get_pixel(77, 17).0[..3], [C.r, C.g, C.b]);
        // Bubble body.
        assert_eq!(canvas.get_pixel(25, 70).0[..3], [C.r, C.g, C.b]);
        // Untouched corner.
        assert_ne!(canvas.get_pixel(0, 0).0[..3], [C.r, C.g, C.b]);
    }

    #[test]
    fn the_loupe_magnifies_the_pixels_under_it() {
        // A canvas whose left half is black and right half is white; a
        // loupe centered on the boundary magnifies it 2x: the point one
        // loupe-radius left of center shows the source pixel half a
        // radius left of center — black — and the mirror point shows
        // white.
        let mut canvas = image::RgbaImage::from_fn(100, 100, |x, _| {
            if x < 50 {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([255, 255, 255, 255])
            }
        });
        let loupe = MarkupItem::loupe(C, (0.3, 0.3, 0.4, 0.4)).unwrap();
        composite(&mut canvas, &[loupe]);
        // Center (50, 50), radius 20. Ring paints at the boundary.
        assert_eq!(canvas.get_pixel(70, 50).0[..3], [C.r, C.g, C.b]);
        // At (40, 50): offset -10 from center → source x = 50 - 10/2 = 45 < 50 → black.
        assert_eq!(canvas.get_pixel(40, 50).0[..3], [0, 0, 0]);
        // At (60, 50): offset +10 → source x = 55 ≥ 50 → white.
        assert_eq!(canvas.get_pixel(60, 50).0[..3], [255, 255, 255]);
    }

    #[test]
    fn text_callouts_paint_glyphs_when_a_font_exists() {
        if system_font().is_none() {
            return;
        }
        let mut canvas = image::RgbaImage::new(200, 100);
        let callout = MarkupItem::text(C, (0.05, 0.25, 0.9, 0.5), "Review").unwrap();
        composite(&mut canvas, &[callout]);
        let painted = canvas.pixels().filter(|p| p[3] > 0).count();
        assert!(painted > 50, "glyph pixels painted: {painted}");
    }

    #[test]
    fn signature_ink_maps_into_its_rect() {
        let mut canvas = image::RgbaImage::new(100, 100);
        let content = SignatureContent::Ink {
            strokes: vec![vec![(0.0, 0.0), (1.0, 1.0)]],
            aspect: 1.0,
        };
        let sig = MarkupItem::signature("sig".into(), C, (0.1, 0.1, 0.5, 0.5), content).unwrap();
        composite(&mut canvas, &[sig]);
        // Stroke space maps into the rect with the shared y flip
        // (`pdf_signature`'s convention): (0,0) lands at the rect's
        // bottom-left (10,60) and (1,1) at the top-right (60,10).
        assert_eq!(canvas.get_pixel(10, 60).0[..3], [C.r, C.g, C.b]);
        assert_eq!(canvas.get_pixel(59, 11).0[..3], [C.r, C.g, C.b]);
    }

    #[test]
    fn compositing_clips_off_canvas_geometry_instead_of_panicking() {
        let mut canvas = image::RgbaImage::new(50, 50);
        // An item whose box left the canvas (a crop remap artifact).
        let off = MarkupItem::star(C, (-0.2, 0.2, 0.4, 0.3)).unwrap();
        let ink = CanvasShape {
            kind: ShapeKind::Ink,
            color: C,
            geometry: ShapeGeometry::Ink {
                points: vec![(-1.0, 0.5), (2.0, 0.5)],
            },
            style: Default::default(),
            text: Default::default(),
        };
        composite(&mut canvas, &[off, MarkupItem::Shape(ink)]);
        // Something clipped at the edge still paints: x=0..5 near y=17.5
        // is inside the star's box.
        let painted = canvas
            .pixels()
            .filter(|p| p.0[..3] == [C.r, C.g, C.b])
            .count();
        assert!(
            painted > 0,
            "clipped geometry still paints its visible part"
        );
    }

    #[test]
    fn crop_remaps_coordinates_without_clamping_or_dropping() {
        // A crop over the right half of the canvas: x maps from
        // (x - 0.5) / 0.5, y stays.
        let star = MarkupItem::star(DEFAULT_COLOR, (0.6, 0.2, 0.2, 0.3)).unwrap();
        let cropped = super::crop_items(&[star], (0.5, 0., 0.5, 1.));
        assert_eq!(cropped.len(), 1);
        assert!(approx_box(cropped[0].bounds(), (0.2, 0.2, 0.4, 0.3)));
        // An item spanning the crop edge keeps its geometry (its
        // coordinates leave 0..1); the composite pass clips it at the
        // raster edge rather than deforming the shape.
        let straddling = MarkupItem::star(DEFAULT_COLOR, (0.4, 0.2, 0.2, 0.3)).unwrap();
        let cropped = super::crop_items(&[straddling], (0.5, 0., 0.5, 1.));
        assert!(approx_box(cropped[0].bounds(), (-0.2, 0.2, 0.4, 0.3)));
        // Ink points remap one by one.
        let ink = CanvasShape {
            kind: ShapeKind::Ink,
            color: DEFAULT_COLOR,
            geometry: ShapeGeometry::Ink {
                points: vec![(0.5, 0.5), (0.75, 0.5)],
            },
            style: Default::default(),
            text: Default::default(),
        };
        let cropped = super::crop_items(&[MarkupItem::Shape(ink)], (0.5, 0., 0.5, 0.5));
        match &cropped[0] {
            MarkupItem::Shape(shape) => match &shape.geometry {
                ShapeGeometry::Ink { points } => {
                    assert_eq!(points[0], (0., 1.));
                    assert!((points[1].0 - 0.5).abs() < 1e-9);
                }
                other => panic!("ink geometry, got {other:?}"),
            },
            other => panic!("shape expected, got {other:?}"),
        }
    }

    #[test]
    fn items_turn_and_flip_with_their_shapes() {
        let star = rect_item();
        let turned = star.turned(1);
        // The box (0.1..0.4, 0.2..0.5) maps to (1-y, x): x in 0.5..0.8,
        // y in 0.1..0.4.
        assert!(approx_box(turned.bounds(), (0.5, 0.1, 0.3, 0.3)));
        let flipped = star.flipped(true);
        assert!(approx_box(flipped.bounds(), (0.6, 0.2, 0.3, 0.3)));
        // An ink shape's whole point list turns.
        let mut draft = ShapeDraft::begin(ShapeKind::Ink);
        draft.press((0.1, 0.1));
        draft.drag((0.1 + MIN_INK_SPACING, 0.2));
        let ink = draft.shape(DEFAULT_COLOR).unwrap();
        let turned_ink = MarkupItem::Shape(ink).turned(1);
        let MarkupItem::Shape(shape) = &turned_ink else {
            panic!("shape expected");
        };
        match &shape.geometry {
            ShapeGeometry::Ink { points } => {
                assert_eq!(points[0], turn_point((0.1, 0.1), 1));
            }
            other => panic!("ink geometry, got {other:?}"),
        }
    }

    #[test]
    fn fill_width_and_text_size_restyle_only_the_kinds_that_draw_them() {
        let star = rect_item();
        let text = MarkupItem::text(C, (0.1, 0.1, 0.5, 0.3), "hi").unwrap();
        let loupe = MarkupItem::loupe(C, (0.1, 0.1, 0.3, 0.3)).unwrap();
        assert!(star.with_next_fill().is_some() && star.with_next_width().is_some());
        assert!(star.with_next_font_size().is_none());
        assert!(text.with_next_font_size().is_some());
        assert!(loupe.with_next_fill().is_none() && loupe.with_next_width().is_none());
        let sig = MarkupItem::signature(
            "s".into(),
            C,
            (0.1, 0.1, 0.5, 0.5),
            SignatureContent::Ink {
                strokes: vec![vec![(0., 0.), (1., 1.)]],
                aspect: 1.,
            },
        )
        .unwrap();
        assert!(sig.with_next_fill().is_none() && sig.with_next_width().is_none());
        assert!(sig.with_next_font_size().is_none());
    }

    #[test]
    fn a_wider_line_and_a_filled_oval_change_the_baked_pixels() {
        let painted = |item: &MarkupItem| {
            let mut canvas = image::RgbaImage::new(400, 400);
            composite(&mut canvas, std::slice::from_ref(item));
            canvas.pixels().filter(|p| p[3] == 255).count()
        };
        let oval = MarkupItem::Shape(CanvasShape {
            kind: ShapeKind::Oval,
            color: C,
            geometry: ShapeGeometry::Corners {
                from: (0.1, 0.1),
                to: (0.9, 0.9),
            },
            style: Default::default(),
            text: Default::default(),
        });
        let wider = oval.with_next_width().unwrap();
        assert!(painted(&wider) > painted(&oval));
        let filled = oval.with_next_fill().unwrap();
        let mut canvas = image::RgbaImage::new(400, 400);
        composite(&mut canvas, &[filled]);
        assert_eq!(canvas.get_pixel(200, 200)[3], 255, "the middle is filled");
    }

    #[test]
    fn a_larger_text_size_bakes_more_ink() {
        if system_font().is_none() {
            return;
        }
        let painted = |item: &MarkupItem| {
            let mut canvas = image::RgbaImage::new(800, 600);
            composite(&mut canvas, std::slice::from_ref(item));
            canvas.pixels().filter(|p| p[3] > 0).count()
        };
        let text = MarkupItem::text(C, (0.05, 0.05, 0.9, 0.9), "Review").unwrap();
        let larger = text.with_next_font_size().unwrap();
        assert!(painted(&larger) > painted(&text));
    }
}
