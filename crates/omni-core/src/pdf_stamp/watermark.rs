//! Text and image watermarks (#583). Placement and the 3×3 anchors are those
//! of [`crate::watermark`]; sizes are in points.

use std::path::PathBuf;

use lopdf::{Document, ObjectId, dictionary};

use super::font::{FontChoice, Fonts};
use super::geometry::place;
use super::{image, write};
use crate::watermark::{self as raster, MAX_TEXT_CHARS, Placement};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layer {
    #[default]
    Over,
    Under,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    Text {
        content: String,
        font: FontChoice,
        /// Points.
        size: f32,
        color: [u8; 3],
    },
    Image {
        path: PathBuf,
        width: ImageWidth,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImageWidth {
    /// Share of the displayed page width.
    Fraction(f32),
    Points(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Watermark {
    pub mark: Mark,
    /// Tile spacing is in points.
    pub placement: Placement,
    /// 0.05 - 1.0.
    pub opacity: f32,
    /// Clockwise.
    pub rotation_deg: f32,
    /// Distance of anchored marks from the edges, in points.
    pub margin: f32,
    pub layer: Layer,
    /// A page range; blank for every page.
    pub pages: String,
}

impl Watermark {
    /// A `Watermark Image…` form applied to a PDF, pixels read as points.
    pub fn from_raster(spec: &raster::WatermarkSpec) -> Self {
        let mark = match &spec.mark {
            raster::Mark::Text {
                content,
                font_size,
                color,
            } => Mark::Text {
                content: content.clone(),
                font: FontChoice::default(),
                size: font_size.map_or(48., |s| s as f32),
                color: *color,
            },
            raster::Mark::Image { path, scale } => Mark::Image {
                path: path.clone(),
                width: ImageWidth::Fraction(*scale),
            },
        };
        Self {
            mark,
            placement: spec.placement,
            opacity: spec.opacity,
            rotation_deg: spec.rotation_deg,
            margin: spec.margin_px.map_or(36., |m| m as f32),
            layer: Layer::Over,
            pages: String::new(),
        }
    }
}

pub(super) fn stamp(
    doc: &mut Document,
    targets: &[(usize, ObjectId)],
    spec: &Watermark,
) -> Result<(), String> {
    if targets.is_empty() {
        return Ok(());
    }
    let opacity = f64::from(spec.opacity.clamp(0.05, 1.0));
    let alpha = doc.add_object(
        dictionary! { "Type" => "ExtGState", "ca" => opacity as f32, "CA" => opacity as f32 },
    );
    let mut fonts = Fonts::default();
    let mut run = None;
    let mut xobject = None;
    match &spec.mark {
        Mark::Text { content, font, .. } => {
            let content = content.trim();
            if content.is_empty() || content.chars().count() > MAX_TEXT_CHARS {
                return Err(format!(
                    "Watermark text is 1 to {MAX_TEXT_CHARS} characters"
                ));
            }
            run = Some(fonts.shape(doc, *font, content)?);
        }
        Mark::Image { path, .. } => xobject = Some(image::embed(doc, path)?),
    }
    let degrees = f64::from(spec.rotation_deg);
    let (sin, cos) = (-degrees).to_radians().sin_cos();
    for &(_, page) in targets {
        let visual = write::frame(doc, page).visual_size();
        let gs = write::free_name(doc, page, "ExtGState", "OmniG");
        let image_name = write::free_name(doc, page, "XObject", "OmniI");
        let size = match (&spec.mark, &xobject) {
            (Mark::Text { size, .. }, _) => {
                let size = f64::from(size.clamp(4., 2000.));
                run.as_ref()
                    .map_or((0., 0.), |r| (r.width(size), r.height(size)))
            }
            (Mark::Image { width, .. }, Some((_, (w, h)))) => {
                let wide = match *width {
                    ImageWidth::Fraction(f) => visual.0 * f64::from(f.clamp(0.01, 1.0)),
                    ImageWidth::Points(p) => f64::from(p.max(1.)),
                };
                (wide, wide * f64::from(*h) / f64::from((*w).max(1)))
            }
            _ => (0., 0.),
        };
        let mut ops = format!("/{gs} gs\n");
        for placed in place(
            visual,
            size,
            degrees,
            spec.placement,
            f64::from(spec.margin),
        ) {
            let (x, y) = placed.center;
            ops.push_str(&format!(
                "q {cos:.6} {sin:.6} {:.6} {cos:.6} {x:.3} {y:.3} cm\n",
                -sin
            ));
            let (left, bottom) = (-size.0 / 2., -size.1 / 2.);
            match (&spec.mark, &run) {
                (
                    Mark::Text {
                        size: points,
                        color,
                        ..
                    },
                    Some(run),
                ) => {
                    let [r, g, b] = color.map(|c| f64::from(c) / 255.);
                    ops.push_str(&format!("{r:.3} {g:.3} {b:.3} rg\n"));
                    ops.push_str(&run.draw(
                        &fonts,
                        left,
                        bottom,
                        f64::from(points.clamp(4., 2000.)),
                    ));
                }
                _ => ops.push_str(&format!(
                    "{:.3} 0 0 {:.3} {left:.3} {bottom:.3} cm /{image_name} Do\n",
                    size.0, size.1
                )),
            }
            ops.push_str("Q\n");
        }
        let images = xobject
            .iter()
            .map(|(id, _)| (image_name.clone(), *id))
            .collect();
        write::attach(
            doc,
            page,
            &ops,
            spec.layer == Layer::Under,
            &[
                ("ExtGState", vec![(gs, alpha)]),
                ("Font", fonts.resources()),
                ("XObject", images),
            ],
        )?;
    }
    fonts.embed(doc)
}
