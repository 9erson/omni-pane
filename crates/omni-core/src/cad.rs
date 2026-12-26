//! 2D CAD (#646): a bounded, read-only DXF reader that projects geometry onto
//! the XY plane and writes a deterministic SVG grouped by DXF layer.
//!
//! Curves are flattened to polylines so block transforms (including uneven
//! scales) stay exact enough for viewing and export.

use dxf::entities::{Entity, EntityType};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f64::consts::{PI, TAU};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;

pub const MAX_DXF_BYTES: u64 = 32 * 1024 * 1024;
/// Files above this size show a header-bounds wireframe preview while parsing.
pub const PREVIEW_THRESHOLD_BYTES: u64 = 256 * 1024;
const PREVIEW_HEADER_LIMIT: u64 = 256 * 1024;
/// Entities drawn, counting every block insertion.
pub const MAX_ENTITIES: usize = 100_000;
const MAX_POINTS: usize = 2_000_000;
/// Text drawn, counting every block insertion.
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
const MAX_TEXT_SHAPES: usize = 100_000;
const MAX_BLOCK_DEPTH: usize = 8;
const CIRCLE_SEGMENTS: usize = 96;
/// Longer side of the SVG canvas, in CSS pixels.
const CANVAS: f64 = 1000.0;

type Point = (f64, f64);

#[derive(Clone, Debug, PartialEq)]
enum Shape {
    Path {
        points: Vec<Point>,
        closed: bool,
        filled: bool,
    },
    Text {
        at: Point,
        height: f64,
        degrees: f64,
        value: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    color: &'static str,
    shape: Shape,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub name: String,
    /// Switched off in the file, so hidden until asked for.
    pub off: bool,
    items: Vec<Item>,
}

impl Layer {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drawing {
    /// Layers holding geometry, by name.
    pub layers: Vec<Layer>,
    /// Lower-left and upper-right corners in drawing units.
    pub bounds: (Point, Point),
    pub entities: usize,
    /// Entity kinds this reader does not draw.
    pub skipped: usize,
}

impl Drawing {
    pub fn off_layers(&self) -> BTreeSet<String> {
        self.layers
            .iter()
            .filter(|layer| layer.off)
            .map(|layer| layer.name.clone())
            .collect()
    }

    /// Inspector rows.
    pub fn rows(&self, hidden: &BTreeSet<String>) -> Vec<(String, String)> {
        let ((x0, y0), (x1, y1)) = self.bounds;
        let shown = self
            .layers
            .iter()
            .filter(|layer| !hidden.contains(&layer.name))
            .count();
        let mut rows = vec![
            (
                "Drawing extent".into(),
                format!("{} × {} units", number(x1 - x0), number(y1 - y0)),
            ),
            (
                "Drawing origin".into(),
                format!("{}, {}", number(x0), number(y0)),
            ),
            ("Entities".into(), self.entities.to_string()),
            (
                "Layers".into(),
                format!("{shown} of {} shown", self.layers.len()),
            ),
        ];
        if self.skipped > 0 {
            rows.push(("Not drawn".into(), format!("{} entities", self.skipped)));
        }
        rows
    }

    /// The drawing as SVG, leaving out `hidden` layers. The canvas always
    /// covers every layer, so toggling one does not move the others.
    pub fn svg(&self, hidden: &BTreeSet<String>) -> String {
        let ((x0, y0), (x1, y1)) = self.bounds;
        let extent = (x1 - x0).max(y1 - y0).max(1e-9);
        let margin = extent * 0.02;
        let (width, height) = (x1 - x0 + margin * 2.0, y1 - y0 + margin * 2.0);
        let scale = CANVAS / width.max(height);
        // Model units are Y-up; SVG is Y-down.
        let map = |(x, y): Point| ((x - x0 + margin) * scale, (y1 - y + margin) * scale);
        let (w, h) = (number(width * scale), number(height * scale));
        let mut out = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" \
             viewBox=\"0 0 {w} {h}\">\n<rect width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>\n"
        );
        for (index, layer) in self.layers.iter().enumerate() {
            if hidden.contains(&layer.name) {
                continue;
            }
            let _ = writeln!(
                out,
                "<g id=\"layer-{index}\" data-layer=\"{}\" fill=\"none\" stroke-width=\"1\" \
                 stroke-linecap=\"round\">",
                escape(&layer.name)
            );
            for item in &layer.items {
                match &item.shape {
                    Shape::Path {
                        points,
                        closed,
                        filled,
                    } => {
                        out.push_str("<path d=\"");
                        for (i, &point) in points.iter().enumerate() {
                            let (x, y) = map(point);
                            let verb = if i == 0 { 'M' } else { 'L' };
                            let _ = write!(out, "{verb}{} {}", number(x), number(y));
                        }
                        if *closed {
                            out.push('Z');
                        }
                        let fill = if *filled { item.color } else { "none" };
                        let _ = writeln!(out, "\" stroke=\"{}\" fill=\"{fill}\"/>", item.color);
                    }
                    Shape::Text {
                        at,
                        height,
                        degrees,
                        value,
                    } => {
                        let (x, y) = map(*at);
                        let (x, y) = (number(x), number(y));
                        let _ = writeln!(
                            out,
                            "<text x=\"{x}\" y=\"{y}\" font-family=\"Helvetica\" \
                             font-size=\"{}\" fill=\"{}\" transform=\"rotate({} {x} {y})\">{}</text>",
                            number(height * scale),
                            item.color,
                            number(-degrees),
                            escape(value)
                        );
                    }
                }
            }
            out.push_str("</g>\n");
        }
        out.push_str("</svg>\n");
        out
    }
}

/// Up to three decimals, without trailing zeros.
fn number(value: f64) -> String {
    let text = format!("{value:.3}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0" } else { text }.into()
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// AutoCAD Color Index, for the named colors; 7 is black on a white sheet.
fn aci(index: u8) -> &'static str {
    match index {
        1 => "#ff0000",
        2 => "#c8a000",
        3 => "#00a000",
        4 => "#00a0a0",
        5 => "#0000ff",
        6 => "#c000c0",
        8 => "#808080",
        9 => "#a0a0a0",
        10..=49 => "#d04000",
        50..=89 => "#809000",
        90..=129 => "#008040",
        130..=169 => "#0070b0",
        170..=209 => "#5030c0",
        210..=249 => "#b00060",
        250..=254 => "#606060",
        _ => "#000000",
    }
}

/// `[a b c d e f]`: x' = a·x + c·y + e, y' = b·x + d·y + f.
#[derive(Clone, Copy)]
struct Affine([f64; 6]);

impl Affine {
    const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    fn apply(&self, (x, y): Point) -> Point {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }

    /// `self` after `inner`.
    fn then(&self, inner: Self) -> Self {
        let [a, b, c, d, ..] = self.0;
        let [ia, ib, ic, id, ie, iff] = inner.0;
        let (e, f) = self.apply((ie, iff));
        Self([
            a * ia + c * ib,
            b * ia + d * ib,
            a * ic + c * id,
            b * ic + d * id,
            e,
            f,
        ])
    }
}

struct Builder<'a> {
    blocks: HashMap<&'a str, &'a dxf::Block>,
    layer_colors: HashMap<String, (&'static str, bool)>,
    layers: BTreeMap<String, Vec<Item>>,
    entities: usize,
    skipped: usize,
    points: usize,
    text_bytes: usize,
    text_shapes: usize,
}

const TOO_BIG: &str = "Drawing has too many entities to show";
const TOO_MUCH_TEXT: &str = "Drawing has too much text to show";

impl<'a> Builder<'a> {
    /// Count text against the drawing-wide caps, before it is copied.
    fn charge_text(&mut self, bytes: usize, shapes: usize) -> Result<(), String> {
        self.text_bytes = self.text_bytes.saturating_add(bytes);
        self.text_shapes = self.text_shapes.saturating_add(shapes);
        if self.text_bytes > MAX_TEXT_BYTES || self.text_shapes > MAX_TEXT_SHAPES {
            return Err(TOO_MUCH_TEXT.into());
        }
        Ok(())
    }

    fn walk(
        &mut self,
        entity: &'a Entity,
        transform: Affine,
        inherited: Option<(&str, &'static str)>,
        depth: usize,
    ) -> Result<(), String> {
        let common = &entity.common;
        if !common.is_visible || common.is_in_paper_space {
            return Ok(());
        }
        self.entities += 1;
        if self.entities > MAX_ENTITIES {
            return Err(TOO_BIG.into());
        }
        // Layer 0 and ByBlock entities take the insertion's look.
        let layer = match inherited {
            Some((layer, _)) if common.layer == "0" => layer.to_owned(),
            _ => common.layer.clone(),
        };
        let color = match common.color.index() {
            Some(index) => aci(index),
            None if common.color.is_by_block() => inherited.map_or("#000000", |(_, c)| c),
            None => self.layer_colors.get(&layer).map_or("#000000", |c| c.0),
        };
        let mut shapes = Vec::new();
        match &entity.specific {
            EntityType::Line(line) => {
                shapes.push(path(vec![xy(&line.p1), xy(&line.p2)], false));
            }
            EntityType::Circle(circle) => {
                let mirror = mirrored(&circle.normal);
                let center = (circle.center.x * mirror, circle.center.y);
                shapes.push(path(arc(center, circle.radius, 0.0, TAU), true));
            }
            EntityType::Arc(a) => {
                let start = a.start_angle.to_radians();
                let sweep = sweep(start, a.end_angle.to_radians());
                let mirror = mirrored(&a.normal);
                let points = arc((a.center.x, a.center.y), a.radius, start, sweep)
                    .into_iter()
                    .map(|(x, y)| (x * mirror, y))
                    .collect();
                shapes.push(path(points, false));
            }
            EntityType::Ellipse(e) => {
                let (ax, ay) = (e.major_axis.x, e.major_axis.y);
                let ratio = e.minor_axis_ratio * mirrored(&e.normal);
                let sweep = sweep(e.start_parameter, e.end_parameter);
                let points = (0..=CIRCLE_SEGMENTS)
                    .map(|i| {
                        let t = e.start_parameter + sweep * i as f64 / CIRCLE_SEGMENTS as f64;
                        let (sin, cos) = t.sin_cos();
                        (
                            e.center.x + ax * cos - ay * ratio * sin,
                            e.center.y + ay * cos + ax * ratio * sin,
                        )
                    })
                    .collect();
                shapes.push(path(points, false));
            }
            EntityType::LwPolyline(line) => {
                let mirror = mirrored(&line.extrusion_direction);
                let vertices: Vec<_> = line
                    .vertices
                    .iter()
                    .map(|v| ((v.x, v.y), v.bulge))
                    .collect();
                let closed = line.flags & 1 != 0;
                let points = polyline(&vertices, closed)
                    .into_iter()
                    .map(|(x, y)| (x * mirror, y))
                    .collect();
                shapes.push(path(points, closed));
            }
            // Bit 16 is a polygon mesh and 64 a polyface mesh.
            EntityType::Polyline(line) if line.flags & (16 | 64) == 0 => {
                let vertices: Vec<_> = line
                    .vertices()
                    .map(|v| (xy(&v.location), v.bulge))
                    .collect();
                let closed = line.flags & 1 != 0;
                shapes.push(path(polyline(&vertices, closed), closed));
            }
            EntityType::Spline(spline) => {
                shapes.push(path(spline_points(spline), spline.flags & 1 != 0));
            }
            EntityType::Solid(s) => {
                // DXF stores the last two corners crossed over.
                let corners = [
                    &s.first_corner,
                    &s.second_corner,
                    &s.fourth_corner,
                    &s.third_corner,
                ];
                shapes.push(Shape::Path {
                    points: corners.into_iter().map(xy).collect(),
                    closed: true,
                    filled: true,
                });
            }
            EntityType::Face3D(f) => {
                let corners = [
                    &f.first_corner,
                    &f.second_corner,
                    &f.third_corner,
                    &f.fourth_corner,
                ];
                shapes.push(path(corners.into_iter().map(xy).collect(), true));
            }
            EntityType::Text(text) => {
                self.charge_text(text.value.len(), 1)?;
                shapes.push(Shape::Text {
                    at: xy(&text.location),
                    height: text.text_height,
                    degrees: text.rotation,
                    value: text.value.clone(),
                });
            }
            EntityType::MText(text) => {
                let extended: usize = text.extended_text.iter().map(String::len).sum();
                self.charge_text(extended + text.text.len(), 0)?;
                let mut value = text.extended_text.concat();
                value.push_str(&text.text);
                let plain = plain_mtext(&value);
                self.charge_text(0, plain.split('\n').count())?;
                for (line, value) in plain.split('\n').enumerate() {
                    shapes.push(Shape::Text {
                        at: (
                            text.insertion_point.x,
                            text.insertion_point.y
                                - text.initial_text_height * (1.0 + 1.4 * line as f64),
                        ),
                        height: text.initial_text_height,
                        degrees: text.rotation_angle,
                        value: value.into(),
                    });
                }
            }
            EntityType::Insert(insert) => {
                let Some(&block) = self.blocks.get(insert.name.as_str()) else {
                    self.skipped += 1;
                    return Ok(());
                };
                if depth >= MAX_BLOCK_DEPTH {
                    return Err("Drawing nests blocks too deeply".into());
                }
                let (sin, cos) = insert.rotation.to_radians().sin_cos();
                let (sx, sy) = (insert.x_scale_factor, insert.y_scale_factor);
                let mirror = mirrored(&insert.extrusion_direction);
                for row in 0..insert.row_count.max(1) {
                    for column in 0..insert.column_count.max(1) {
                        let dx = f64::from(column) * insert.column_spacing;
                        let dy = f64::from(row) * insert.row_spacing;
                        let place = Affine([
                            cos * mirror,
                            sin,
                            -sin * mirror,
                            cos,
                            (insert.location.x + dx * cos - dy * sin) * mirror,
                            insert.location.y + dx * sin + dy * cos,
                        ]);
                        let local = Affine([
                            sx,
                            0.0,
                            0.0,
                            sy,
                            -block.base_point.x * sx,
                            -block.base_point.y * sy,
                        ]);
                        let inner = transform.then(place).then(local);
                        // Empty blocks in a huge array still cost a turn.
                        self.entities += 1;
                        if self.entities > MAX_ENTITIES {
                            return Err(TOO_BIG.into());
                        }
                        for child in &block.entities {
                            self.walk(child, inner, Some((&layer, color)), depth + 1)?;
                        }
                    }
                }
                return Ok(());
            }
            _ => {
                self.skipped += 1;
                return Ok(());
            }
        }
        for mut shape in shapes {
            match &mut shape {
                Shape::Path { points, .. } => {
                    self.points += points.len();
                    if self.points > MAX_POINTS {
                        return Err(TOO_BIG.into());
                    }
                    points.iter_mut().for_each(|p| *p = transform.apply(*p));
                    if points.len() < 2 || !points.iter().all(finite) {
                        self.skipped += 1;
                        continue;
                    }
                }
                Shape::Text {
                    at,
                    height,
                    degrees,
                    value,
                } => {
                    let (sin, cos) = degrees.to_radians().sin_cos();
                    let origin = transform.apply(*at);
                    let along = transform.apply((at.0 + cos, at.1 + sin));
                    let up = transform.apply((at.0 - sin, at.1 + cos));
                    *degrees = (along.1 - origin.1).atan2(along.0 - origin.0).to_degrees();
                    *height *= (up.0 - origin.0).hypot(up.1 - origin.1);
                    *at = origin;
                    if value.trim().is_empty() || !finite(at) || !(*height > 0.0) {
                        continue;
                    }
                }
            }
            self.layers
                .entry(layer.clone())
                .or_default()
                .push(Item { color, shape });
        }
        Ok(())
    }
}

fn finite(p: &Point) -> bool {
    // Far beyond any real drawing, and keeps the canvas math finite.
    p.0.abs() < 1e12 && p.1.abs() < 1e12
}

fn xy(p: &dxf::Point) -> Point {
    (p.x, p.y)
}

/// -1 for entities whose object coordinates look down the Z axis.
fn mirrored(normal: &dxf::Vector) -> f64 {
    if normal.z < 0.0 { -1.0 } else { 1.0 }
}

fn path(points: Vec<Point>, closed: bool) -> Shape {
    Shape::Path {
        points,
        closed,
        filled: false,
    }
}

/// Counter-clockwise angle from `start` to `end`; equal angles are a full turn.
fn sweep(start: f64, end: f64) -> f64 {
    let sweep = (end - start).rem_euclid(TAU);
    if sweep < 1e-9 { TAU } else { sweep }
}

fn arc(center: Point, radius: f64, start: f64, sweep: f64) -> Vec<Point> {
    let steps = ((sweep.abs() / TAU * CIRCLE_SEGMENTS as f64).ceil() as usize).clamp(2, 192);
    (0..=steps)
        .map(|i| {
            let (sin, cos) = (start + sweep * i as f64 / steps as f64).sin_cos();
            (center.0 + radius * cos, center.1 + radius * sin)
        })
        .collect()
}

/// Vertices with DXF bulges (`tan(angle / 4)` of the arc to the next vertex).
fn polyline(vertices: &[(Point, f64)], closed: bool) -> Vec<Point> {
    let mut points = Vec::new();
    for (i, &(from, bulge)) in vertices.iter().enumerate() {
        points.push(from);
        let next = match vertices.get(i + 1) {
            Some(next) => next.0,
            None if closed => vertices[0].0,
            None => break,
        };
        if bulge.abs() < 1e-9 || !bulge.is_finite() || points.len() > MAX_POINTS {
            continue;
        }
        let (dx, dy) = (next.0 - from.0, next.1 - from.1);
        let offset = (1.0 - bulge * bulge) / (4.0 * bulge);
        let center = (
            (from.0 + next.0) / 2.0 - dy * offset,
            (from.1 + next.1) / 2.0 + dx * offset,
        );
        let radius = (from.0 - center.0).hypot(from.1 - center.1);
        let start = (from.1 - center.1).atan2(from.0 - center.0);
        let angle = 4.0 * bulge.atan();
        let curve = arc(center, radius, start, angle.clamp(-2.0 * PI, 2.0 * PI));
        points.extend_from_slice(&curve[1..curve.len() - 1]);
    }
    points
}

/// De Boor evaluation of the (rational) B-spline, falling back to the fit or
/// control points when the knots do not describe one.
fn spline_points(spline: &dxf::entities::Spline) -> Vec<Point> {
    let control: Vec<Point> = spline.control_points.iter().map(xy).collect();
    let knots = &spline.knot_values;
    let degree = spline.degree_of_curve.max(0) as usize;
    let valid = (1..=10).contains(&degree)
        && control.len() > degree
        && control.len() <= 4096
        && knots.len() == control.len() + degree + 1
        && knots.windows(2).all(|w| w[0] <= w[1]);
    if !valid {
        return if spline.fit_points.len() > 1 {
            spline.fit_points.iter().map(xy).collect()
        } else {
            control
        };
    }
    let (first, last) = (knots[degree], knots[control.len()]);
    let steps = (control.len() * 16).min(4096);
    (0..=steps)
        .map(|step| {
            let t = first + (last - first) * step as f64 / steps as f64;
            let span = (degree..control.len() - 1)
                .find(|&i| t < knots[i + 1])
                .unwrap_or(control.len() - 1);
            let mut d: Vec<[f64; 3]> = (0..=degree)
                .map(|j| {
                    let i = span - degree + j;
                    let w = spline.weight_values.get(i).copied().unwrap_or(1.0);
                    [control[i].0 * w, control[i].1 * w, w]
                })
                .collect();
            for r in 1..=degree {
                for j in (r..=degree).rev() {
                    let i = span - degree + j;
                    let width = knots[i + degree - r + 1] - knots[i];
                    let a = if width > 0.0 {
                        (t - knots[i]) / width
                    } else {
                        0.0
                    };
                    d[j] = std::array::from_fn(|k| (1.0 - a) * d[j - 1][k] + a * d[j][k]);
                }
            }
            let [x, y, w] = d[degree];
            (x / w, y / w)
        })
        .collect()
}

/// MText without its inline formatting codes.
fn plain_mtext(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '{' | '}' => {}
            '\\' => match chars.next() {
                Some('P') => out.push('\n'),
                Some(c @ ('\\' | '{' | '}')) => out.push(c),
                Some('~') => out.push(' '),
                Some('L' | 'l' | 'O' | 'o' | 'K' | 'k') => {}
                // Codes with a value end at a semicolon.
                Some(_) => {
                    chars.by_ref().find(|&c| c == ';');
                }
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}

pub fn parse_dxf(bytes: &[u8]) -> Result<Drawing, String> {
    if bytes.len() as u64 > MAX_DXF_BYTES {
        return Err("DXF exceeds the 32 MiB limit".into());
    }
    let source = dxf::Drawing::load(&mut &bytes[..])
        .map_err(|error| format!("Unable to read DXF: {error}"))?;
    let mut builder = Builder {
        blocks: source.blocks().map(|b| (b.name.as_str(), b)).collect(),
        layer_colors: source
            .layers()
            .map(|layer| {
                let color = layer.color.index().map_or("#000000", aci);
                (layer.name.clone(), (color, !layer.is_layer_on))
            })
            .collect(),
        layers: BTreeMap::new(),
        entities: 0,
        skipped: 0,
        points: 0,
        text_bytes: 0,
        text_shapes: 0,
    };
    for entity in source.entities() {
        builder.walk(entity, Affine::IDENTITY, None, 0)?;
    }

    let (mut min, mut max) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
    let mut grow = |(x, y): Point| {
        min = (min.0.min(x), min.1.min(y));
        max = (max.0.max(x), max.1.max(y));
    };
    for item in builder.layers.values().flatten() {
        match &item.shape {
            Shape::Path { points, .. } => points.iter().copied().for_each(&mut grow),
            Shape::Text {
                at, height, value, ..
            } => {
                grow(*at);
                // An estimate: the font is chosen at render time.
                grow((
                    at.0 + height * 0.6 * value.chars().count() as f64,
                    at.1 + height,
                ));
            }
        }
    }
    if builder.layers.is_empty() {
        return Err("No drawable 2D geometry in this DXF".into());
    }
    let layers = builder
        .layers
        .into_iter()
        .map(|(name, items)| Layer {
            off: builder.layer_colors.get(&name).is_some_and(|c| c.1),
            name,
            items,
        })
        .collect();
    Ok(Drawing {
        layers,
        bounds: (min, max),
        entities: builder.entities,
        skipped: builder.skipped,
    })
}

/// Lightweight header-only preview for progressive DXF loading.
#[derive(Clone, Debug, PartialEq)]
pub struct DxfPreview {
    /// Lower-left and upper-right corners in drawing units.
    pub bounds: (Point, Point),
    /// File size in bytes when read from disk.
    pub bytes: u64,
    /// Header `$ACADVER` string, if present.
    pub version: Option<String>,
}

impl DxfPreview {
    /// Render a lightweight dashed bounding-box wireframe SVG matching
    /// [`Drawing::svg`]'s canvas projection.
    pub fn svg(&self) -> String {
        let ((x0, y0), (x1, y1)) = self.bounds;
        let extent = (x1 - x0).max(y1 - y0).max(1e-9);
        let margin = extent * 0.02;
        let (width, height) = (x1 - x0 + margin * 2.0, y1 - y0 + margin * 2.0);
        let scale = CANVAS / width.max(height);
        let (w_num, h_num) = (width * scale, height * scale);
        let (w, h) = (number(w_num), number(h_num));
        let pad = number(margin * scale);
        let rw = number(((x1 - x0) * scale).max(1.0));
        let rh = number(((y1 - y0) * scale).max(1.0));
        let cx = number(w_num * 0.5);
        let cy = number(h_num * 0.5);
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" \
             viewBox=\"0 0 {w} {h}\">\n\
             <rect width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>\n\
             <rect x=\"{pad}\" y=\"{pad}\" width=\"{rw}\" height=\"{rh}\" \
             fill=\"#f8fafc\" stroke=\"#64748b\" stroke-width=\"1.5\" stroke-dasharray=\"8 6\"/>\n\
             <line x1=\"{pad}\" y1=\"{cy}\" x2=\"{}\" y2=\"{cy}\" stroke=\"#cbd5e1\" stroke-width=\"1\"/>\n\
             <line x1=\"{cx}\" y1=\"{pad}\" x2=\"{cx}\" y2=\"{}\" stroke=\"#cbd5e1\" stroke-width=\"1\"/>\n\
             </svg>\n",
            number(margin * scale + ((x1 - x0) * scale).max(1.0)),
            number(margin * scale + ((y1 - y0) * scale).max(1.0)),
        )
    }
}

fn valid_preview_bounds(min: Point, max: Point) -> bool {
    finite(&min)
        && finite(&max)
        && min.0 <= max.0
        && min.1 <= max.1
        && (max.0 - min.0 > 0.0 || max.1 - min.1 > 0.0)
}

/// Fast single-pass scan of an ASCII DXF `HEADER` section for bounds
/// (`$EXTMIN`/`$EXTMAX`, falling back to `$LIMMIN`/`$LIMMAX`) and `$ACADVER`.
/// Returns `None` for binary DXF or headers without valid finite bounds.
pub fn parse_preview_header(bytes: &[u8]) -> Option<DxfPreview> {
    if bytes.starts_with(b"AutoCAD Binary DXF") {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    let mut in_header = false;
    let mut var: Option<&str> = None;
    let mut version: Option<String> = None;
    let mut ext_min = (None, None);
    let mut ext_max = (None, None);
    let mut lim_min = (None, None);
    let mut lim_max = (None, None);

    while let (Some(code_line), Some(value_line)) = (lines.next(), lines.next()) {
        let code = code_line.trim();
        let value = value_line.trim();
        if code == "0" {
            if value.eq_ignore_ascii_case("ENDSEC") && in_header {
                break;
            }
            if value.eq_ignore_ascii_case("SECTION") {
                continue;
            }
            if !in_header
                && (value.eq_ignore_ascii_case("BLOCKS")
                    || value.eq_ignore_ascii_case("ENTITIES")
                    || value.eq_ignore_ascii_case("TABLES"))
            {
                break;
            }
        }
        if code == "2" && !in_header {
            if value.eq_ignore_ascii_case("HEADER") {
                in_header = true;
            } else if value.eq_ignore_ascii_case("BLOCKS")
                || value.eq_ignore_ascii_case("ENTITIES")
                || value.eq_ignore_ascii_case("TABLES")
            {
                break;
            }
            continue;
        }
        if !in_header {
            continue;
        }
        match code {
            "9" => var = Some(value),
            "1" if var == Some("$ACADVER") && !value.is_empty() => {
                version = Some(value.to_owned());
            }
            "10" => {
                if let Ok(x) = value.parse::<f64>() {
                    match var {
                        Some("$EXTMIN") => ext_min.0 = Some(x),
                        Some("$EXTMAX") => ext_max.0 = Some(x),
                        Some("$LIMMIN") => lim_min.0 = Some(x),
                        Some("$LIMMAX") => lim_max.0 = Some(x),
                        _ => {}
                    }
                }
            }
            "20" => {
                if let Ok(y) = value.parse::<f64>() {
                    match var {
                        Some("$EXTMIN") => ext_min.1 = Some(y),
                        Some("$EXTMAX") => ext_max.1 = Some(y),
                        Some("$LIMMIN") => lim_min.1 = Some(y),
                        Some("$LIMMAX") => lim_max.1 = Some(y),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let bounds = [(ext_min, ext_max), (lim_min, lim_max)]
        .into_iter()
        .find_map(|((x0, y0), (x1, y1))| {
            let min = (x0?, y0?);
            let max = (x1?, y1?);
            valid_preview_bounds(min, max).then_some((min, max))
        })?;

    Some(DxfPreview {
        bounds,
        bytes: bytes.len() as u64,
        version,
    })
}

/// Read only the DXF header to produce a fast wireframe preview without
/// parsing entities or blocks.
pub fn preview_bounds(path: &Path) -> Result<DxfPreview, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let total_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut header = Vec::new();
    file.take(PREVIEW_HEADER_LIMIT)
        .read_to_end(&mut header)
        .map_err(|e| e.to_string())?;
    let mut preview = parse_preview_header(&header)
        .ok_or_else(|| "No preview bounds in DXF header".to_owned())?;
    preview.bytes = total_bytes;
    Ok(preview)
}

/// Read and parse `path`, never writing to it.
pub fn read(path: &Path) -> Result<Drawing, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_DXF_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    parse_dxf(&bytes)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A DXF with a line and a circle on `walls`, an arc on `doors` and a
    /// block inserted twice on `parts`.
    pub(crate) fn fixture() -> Vec<u8> {
        use dxf::entities::{Arc, Circle, Insert, Line, Text};
        let mut drawing = dxf::Drawing::new();
        drawing.header.version = dxf::enums::AcadVersion::R2000;
        let on = |layer: &str, specific| {
            let mut entity = Entity::new(specific);
            entity.common.layer = layer.into();
            entity
        };
        drawing.add_entity(on(
            "walls",
            EntityType::Line(Line::new(
                dxf::Point::new(0.0, 0.0, 0.0),
                dxf::Point::new(100.0, 0.0, 0.0),
            )),
        ));
        drawing.add_entity(on(
            "walls",
            EntityType::Circle(Circle::new(dxf::Point::new(50.0, 25.0, 0.0), 25.0)),
        ));
        drawing.add_entity(on(
            "doors",
            EntityType::Arc(Arc::new(dxf::Point::new(0.0, 0.0, 0.0), 10.0, 0.0, 90.0)),
        ));
        drawing.add_entity(on(
            "notes",
            EntityType::Text(Text {
                location: dxf::Point::new(5.0, 40.0, 0.0),
                text_height: 5.0,
                value: "A<B".into(),
                ..Default::default()
            }),
        ));
        let mut block = dxf::Block {
            name: "tick".into(),
            ..Default::default()
        };
        block.entities.push(on(
            "0",
            EntityType::Line(Line::new(
                dxf::Point::new(0.0, 0.0, 0.0),
                dxf::Point::new(0.0, 5.0, 0.0),
            )),
        ));
        drawing.add_block(block);
        for x in [20.0, 80.0] {
            drawing.add_entity(on(
                "parts",
                EntityType::Insert(Insert {
                    name: "tick".into(),
                    location: dxf::Point::new(x, 0.0, 0.0),
                    ..Default::default()
                }),
            ));
        }
        let mut out = Vec::new();
        drawing.save(&mut out).unwrap();
        out
    }

    #[test]
    fn fixture_groups_by_layer_with_bounds_and_counts() {
        let drawing = parse_dxf(&fixture()).unwrap();
        let layers: Vec<_> = drawing
            .layers
            .iter()
            .map(|l| (l.name.as_str(), l.len()))
            .collect();
        assert_eq!(
            layers,
            [("doors", 1), ("notes", 1), ("parts", 2), ("walls", 2)]
        );
        let ((x0, y0), (x1, y1)) = drawing.bounds;
        assert!(x0.abs() < 1e-6 && y0.abs() < 1e-6);
        assert!((x1 - 100.0).abs() < 1e-6 && (y1 - 50.0).abs() < 1e-6);
        assert_eq!(drawing.skipped, 0);
    }

    #[test]
    fn svg_is_deterministic_valid_and_drops_hidden_layers() {
        let drawing = parse_dxf(&fixture()).unwrap();
        let all = drawing.svg(&BTreeSet::new());
        assert_eq!(all, drawing.svg(&BTreeSet::new()));
        roxmltree::Document::parse(&all).unwrap();
        assert!(all.contains("data-layer=\"walls\""));
        assert!(all.contains("A&lt;B"));
        let some = drawing.svg(&BTreeSet::from(["walls".to_owned()]));
        assert!(!some.contains("data-layer=\"walls\""));
        assert!(some.contains("data-layer=\"doors\""));
        // The canvas does not move.
        assert_eq!(all.lines().next(), some.lines().next());
    }

    #[test]
    fn bulge_one_is_a_semicircle() {
        let points = polyline(&[((0.0, 0.0), 1.0), ((2.0, 0.0), 0.0)], false);
        let low = points.iter().map(|p| p.1).fold(0.0, f64::min);
        assert!((low + 1.0).abs() < 1e-3, "{low}");
    }

    /// A block holding `specific`, inserted as a 4×5 array.
    fn arrayed(specific: EntityType) -> Vec<u8> {
        let mut drawing = dxf::Drawing::new();
        drawing.header.version = dxf::enums::AcadVersion::R2000;
        let mut block = dxf::Block {
            name: "b".into(),
            ..Default::default()
        };
        block.entities.push(Entity::new(specific));
        drawing.add_block(block);
        drawing.add_entity(Entity::new(EntityType::Insert(dxf::entities::Insert {
            name: "b".into(),
            row_count: 4,
            column_count: 5,
            row_spacing: 1.0,
            column_spacing: 1.0,
            ..Default::default()
        })));
        let mut out = Vec::new();
        drawing.save(&mut out).unwrap();
        out
    }

    #[test]
    fn block_instances_cannot_multiply_text_past_the_caps() {
        let long = arrayed(EntityType::Text(dxf::entities::Text {
            value: "x".repeat(1 << 20),
            text_height: 1.0,
            ..Default::default()
        }));
        assert_eq!(parse_dxf(&long).unwrap_err(), TOO_MUCH_TEXT);
        let lines = arrayed(EntityType::MText(dxf::entities::MText {
            text: "x\\P".repeat(10_000),
            initial_text_height: 1.0,
            ..Default::default()
        }));
        assert_eq!(parse_dxf(&lines).unwrap_err(), TOO_MUCH_TEXT);
    }

    #[test]
    fn broken_empty_and_oversized_files_are_refused() {
        assert!(parse_dxf(b"not a drawing").is_err());
        let mut empty = Vec::new();
        dxf::Drawing::new().save(&mut empty).unwrap();
        assert!(parse_dxf(&empty).unwrap_err().contains("No drawable"));
        assert!(parse_dxf(&vec![b' '; MAX_DXF_BYTES as usize + 1]).is_err());
    }

    #[test]
    fn preview_header_extracts_bounds_and_renders_valid_svg() {
        let dxf_header = b"0\nSECTION\n2\nHEADER\n\
            9\n$ACADVER\n1\nAC1015\n\
            9\n$EXTMIN\n10\n0.0\n20\n-10.0\n30\n0.0\n\
            9\n$EXTMAX\n10\n120.5\n20\n40.0\n30\n0.0\n\
            0\nENDSEC\n0\nSECTION\n2\nENTITIES\n";
        let preview = parse_preview_header(dxf_header).unwrap();
        assert_eq!(preview.version.as_deref(), Some("AC1015"));
        assert_eq!(preview.bounds, ((0.0, -10.0), (120.5, 40.0)));
        let svg = preview.svg();
        roxmltree::Document::parse(&svg).unwrap();
        assert!(svg.contains("stroke-dasharray=\"8 6\""));
    }

    #[test]
    fn preview_header_falls_back_to_limits_and_rejects_binary() {
        let inverted_extents = b"0\nSECTION\n2\nHEADER\n\
            9\n$EXTMIN\n10\n1e20\n20\n1e20\n\
            9\n$EXTMAX\n10\n-1e20\n20\n-1e20\n\
            9\n$LIMMIN\n10\n0.0\n20\n0.0\n\
            9\n$LIMMAX\n10\n420.0\n20\n297.0\n\
            0\nENDSEC\n";
        let preview = parse_preview_header(inverted_extents).unwrap();
        assert_eq!(preview.bounds, ((0.0, 0.0), (420.0, 297.0)));
        assert!(parse_preview_header(b"AutoCAD Binary DXF\r\n\x1a\0").is_none());
    }
}
