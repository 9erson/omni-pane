//! Worker-side canvas shape baking (#443): the shapes the session model
//! carries are baked into page content after the page's own content, as
//! [`baked_object_count`] objects each: one path for a drawn shape, the
//! frame and one text object per line for a text box, the magnified image
//! and its ring for a loupe.
//!
//! The tail protocol: the shapes a session has baked onto a page always
//! occupy the last `tail` objects of that page's object list, because
//! every shape write goes through the same staged pipeline as the page
//! edits (stage on a copy of the document bytes, verify, swap) and each
//! write replaces the whole tail region. The viewer reads `tail` from the
//! session model it keeps in lockstep with the worker, so identifying
//! "our" objects needs no markers on the page. Undo/redo never repaints —
//! it swaps whole-document byte snapshots that already carry the right
//! tail — and page moves/deletes copy or drop the shapes with their page.
//!
//! Two pdfium quirks (observed against chromium/8206) shape this module:
//! `FPDFPage_GenerateContent` segfaults when pdfium-render invokes it from
//! inside the object-removal path, and destroying an object that was just
//! removed from its page segfaults on drop. So every page here runs with
//! `Manual` content regeneration while it is mutated — one explicit
//! regeneration at the end — and removed objects are deliberately leaked:
//! pdfium detaches them from the page and the document frees them when it
//! closes, so the leak lives exactly as long as one staged write.

use super::*;
use omni_core::pdf_markup::{
    CanvasShape, LOUPE_MAGNIFICATION, SHAPE_STROKE_POINTS, ShapeKind, ShapePath, TEXT_LINE_HEIGHT,
    TEXT_PADDING, baked_object_count, point_in_box, shape_paths_in_points, wrap_text,
};
use omni_core::pdf_redact::RedactionMark;
use omni_core::pdf_signature::{SignatureContent, SignaturePlacement};

/// Replace a page's baked markup region (#443/#444) with `shapes`,
/// `signatures` and the pending redaction `marks`: drop the previous
/// `tail` objects, then draw the flat-form overlays, each shape, each
/// signature as one page object and each mark as one opaque box, in that
/// order. Shapes, signatures and marks end the list, so a reopened
/// document can address them without knowing about overlays. Nothing under a mark is removed here: that happens only in
/// the confirmed save (`redact::apply_redaction_scrub`). Runs on the staged
/// copy `mutate_document_in_worker` prepares, so a failure never leaves a
/// half-drawn tail behind.
pub(super) fn apply_shape_mutation(
    doc: &mut PdfDocument<'_>,
    page_index: u32,
    tail: usize,
    shapes: &[CanvasShape],
    signatures: &[SignaturePlacement],
    contents: &[SignatureContent],
    marks: &[RedactionMark],
    overlays: &[omni_core::pdf_forms::FormFieldOverlay],
) -> Result<(), String> {
    let idx = u16::try_from(page_index).map_err(|_| "Page index out of bounds".to_owned())?;
    // The page box and rotation come off the live page first; the values
    // are plain numbers, so the borrow ends before the mutation below.
    let (quarters, visible) = {
        let page = doc
            .pages()
            .get(idx)
            .map_err(|_| "Cannot open the shape page".to_owned())?;
        let quarters = rotation_quarters(page.rotation().map_err(|_| "Invalid page rotation")?);
        (quarters, markup::visible_box(&page)?)
    };
    // The redaction regions in unrotated page points: the frame the scrub
    // removes objects from and the boxes bake into.
    let targets = marks
        .iter()
        .map(|mark| {
            mark.points_in(visible, quarters)
                .ok_or("Cannot read the page boxes")
        })
        .collect::<Result<Vec<_>, _>>()?;
    // 1. Drop the previously baked objects, descending so removing one
    //    never shifts a later index, and commit: the loupe magnifies the
    //    page as it is without them.
    {
        let mut page = doc
            .pages_mut()
            .get(idx)
            .map_err(|_| "Cannot open the shape page".to_owned())?;
        page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
        let object_count = usize::from(page.objects().len());
        let tail = tail.min(object_count);
        for offset in (0..tail).rev() {
            let index = object_count - tail + offset;
            let object = page
                .objects_mut()
                .remove_object_at_index(index)
                .map_err(|_| "Cannot remove a baked shape".to_owned())?;
            std::mem::forget(object);
        }
        if tail > 0 {
            page.regenerate_content()
                .map_err(|_| "Cannot regenerate the page content".to_owned())?;
        }
    }
    let rendered = shapes
        .iter()
        .any(|shape| shape.kind == ShapeKind::Loupe)
        .then(|| render_page(doc, idx))
        .transpose()?;
    // Objects build against the document's bindings before the page is
    // borrowed mutably again.
    let mut shape_objects: Vec<PdfPageObject<'_>> = Vec::new();
    let font = doc.fonts_mut().new_built_in(PdfFontBuiltin::Helvetica);
    for shape in shapes {
        build_shape(
            doc,
            font,
            shape,
            visible,
            quarters,
            rendered.as_ref(),
            &mut shape_objects,
        )?;
    }
    // Signature ink pre-builds in the rendered page's rotated basis; typed
    // signatures become text objects mapped onto the same rotated box
    // (created, measured, then transformed with one matrix). All pre-build
    // against the document before the page borrow below.
    let at = |x: f64, y: f64| point_in_box(x, y, visible, quarters);
    let unit = |from: (f64, f64), to: (f64, f64)| {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx.hypot(dy).max(1e-6);
        ((dx / length) as f32, (dy / length) as f32)
    };
    let mut signature_objects: Vec<PdfPageObject<'_>> = Vec::new();
    for (placement, content) in signatures.iter().zip(contents.iter()) {
        let (x, y, w, h) = placement.rect;
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) || w <= 0. || h <= 0.
        {
            return Err("Cannot draw the signature".to_owned());
        }
        match content {
            SignatureContent::Ink { strokes, .. } => {
                let subpaths: Vec<Vec<(f64, f64)>> = strokes
                    .iter()
                    .map(|stroke| {
                        stroke
                            .iter()
                            .map(|&(sx, sy)| at(x + sx * w, y + sy * h))
                            .collect()
                    })
                    .collect();
                // Ink strokes are black, like a pen signature, at the
                // shape stroke width.
                let stroke = PdfColor::new(0, 0, 0, 255);
                let width = PdfPoints::new(SHAPE_STROKE_POINTS as f32);
                let object = stroke_path_object(doc, &subpaths, stroke, width)?;
                signature_objects.push(PdfPageObject::Path(object));
            }
            SignatureContent::Typed { text, .. } => {
                let origin = at(x, y + h);
                let right = at(x + w, y + h);
                let top_left = at(x, y);
                let along_vec = (right.0 - origin.0, right.1 - origin.1);
                let up_vec = (top_left.0 - origin.0, top_left.1 - origin.1);
                let height = up_vec.0.hypot(up_vec.1).max(1.);
                // Load the slanted built-in font, then create the text
                // object at the rect's height and map its bounds onto the
                // rotated placement box.
                let token = {
                    let fonts = doc.fonts_mut();
                    fonts.new_built_in(signature_builtin_font(content))
                };
                let mut text_object =
                    PdfPageTextObject::new(doc, text, token, PdfPoints::new(height as f32))
                        .map_err(|_| "Cannot draw the signature".to_owned())?;
                // Measure the fresh object's bounds and build one matrix
                // mapping them exactly onto the rendered placement box.
                let quad = text_object
                    .bounds()
                    .map_err(|_| "Cannot measure the signature".to_owned())?;
                let (bl_x, bl_y, tr_x, tr_y) = (
                    f64::from(quad.left().value),
                    f64::from(quad.bottom().value),
                    f64::from(quad.right().value),
                    f64::from(quad.top().value),
                );
                let (tw, th) = ((tr_x - bl_x).max(1e-3), (tr_y - bl_y).max(1e-3));
                let (a, b) = (along_vec.0 / tw, along_vec.1 / tw);
                let (c, d) = (up_vec.0 / th, up_vec.1 / th);
                let matrix = PdfMatrix::new(
                    a as f32,
                    b as f32,
                    c as f32,
                    d as f32,
                    (origin.0 - a * bl_x - c * bl_y) as f32,
                    (origin.1 - b * bl_x - d * bl_y) as f32,
                );
                text_object
                    .apply_matrix(matrix)
                    .map_err(|_| "Cannot place the signature".to_owned())?;
                text_object
                    .set_fill_color(PdfColor::new(0, 0, 0, 255))
                    .map_err(|_| "Cannot color the signature".to_owned())?;
                signature_objects.push(PdfPageObject::Text(text_object));
            }
        }
    }
    // One page handle for the whole mutation: with `Manual` regeneration
    // every step lands in the same object list, and the explicit
    // regeneration at the end commits it (see the module comment).
    let mut page = doc
        .pages_mut()
        .get(idx)
        .map_err(|_| "Cannot open the shape page".to_owned())?;
    page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
    // Draw each flat-form overlay as one text object (#446) — the
    //     typed value on the detected blank, one object per overlay so
    //     the tail invariant holds. An overlay with no text yet still
    //     owns one (blank) object so removal arithmetic stays exact.
    for overlay in overlays {
        let (x, y, w, h) = overlay.rect;
        let origin = at(x, y + h);
        let right = at(x + w, y + h);
        let top_left = at(x, y);
        let along = unit(origin, right);
        let up = unit(origin, top_left);
        let height = (top_left.0 - origin.0).hypot(top_left.1 - origin.1).max(1.);
        let token = {
            let fonts = doc.fonts_mut();
            fonts.new_built_in(PdfFontBuiltin::Helvetica)
        };
        let mut text_object = PdfPageTextObject::new(
            doc,
            // A space keeps an empty overlay's object real: pdfium
            // refuses to create zero-glyph text.
            if overlay.text.is_empty() {
                " "
            } else {
                &overlay.text
            },
            token,
            PdfPoints::new((height * 0.85) as f32),
        )
        .map_err(|_| "Cannot draw the form field".to_owned())?;
        // Fresh text objects sit at the origin: rotate and translate them
        // onto the rendered overlay box's bottom-left corner.
        let quad = text_object
            .bounds()
            .map_err(|_| "Cannot measure the form field".to_owned())?;
        let (bl_x, bl_y) = (f64::from(quad.left().value), f64::from(quad.bottom().value));
        text_object
            .apply_matrix(PdfMatrix::new(
                along.0,
                along.1,
                up.0,
                up.1,
                (origin.0 - f64::from(along.0) * bl_x - f64::from(up.0) * bl_y) as f32,
                (origin.1 - f64::from(along.1) * bl_x - f64::from(up.1) * bl_y) as f32,
            ))
            .map_err(|_| "Cannot place the form field".to_owned())?;
        text_object
            .set_fill_color(PdfColor::new(20, 40, 90, 255))
            .map_err(|_| "Cannot color the form field".to_owned())?;
        page.objects_mut()
            .add_text_object(text_object)
            .map_err(|_| "Cannot bake the form field".to_owned())?;
    }
    // 2. Draw the shapes, then the signatures, one object per placement.
    for object in shape_objects.into_iter().chain(signature_objects) {
        page.objects_mut()
            .add_object(object)
            .map_err(|_| "Cannot draw the markup".to_owned())?;
    }
    // 2c. Draw each redaction mark as one opaque black box (#445). The
    //     boxes close the tail: a shape edit on a redacted page redraws
    //     them with everything else, and the post-save marks keep them
    //     baked permanently.
    for &(l, b, r, t) in &targets {
        page.objects_mut()
            .create_path_object_rect(
                PdfRect::new_from_values(b as f32, l as f32, t as f32, r as f32),
                None,
                None,
                Some(redact::redaction_fill()),
            )
            .map_err(|_| "Cannot bake the redaction box".to_owned())?;
    }
    // 3. Commit: with `Manual` strategy nothing regenerated along the
    //    way, and the save path serializes only regenerated content.
    page.regenerate_content()
        .map_err(|_| "Cannot regenerate the page content".to_owned())?;
    Ok(())
}

/// The PDFium built-in font behind a typed signature's model font.
fn signature_builtin_font(content: &SignatureContent) -> PdfFontBuiltin {
    match content {
        SignatureContent::Typed { font, .. } => match font {
            omni_core::pdf_signature::SignatureFont::TimesItalic => PdfFontBuiltin::TimesItalic,
            omni_core::pdf_signature::SignatureFont::HelveticaOblique => {
                PdfFontBuiltin::HelveticaOblique
            }
            omni_core::pdf_signature::SignatureFont::CourierOblique => {
                PdfFontBuiltin::CourierOblique
            }
        },
        SignatureContent::Ink { .. } => PdfFontBuiltin::TimesItalic,
    }
}

/// Pixels the loupe samples the page at, per point, and the raster cap.
const LOUPE_PIXELS_PER_POINT: f64 = 4.0;
const LOUPE_RASTER_CAP: f64 = 3000.0;

/// The page as rendered, for the loupe to magnify.
fn render_page(doc: &PdfDocument<'_>, idx: u16) -> Result<image::RgbaImage, String> {
    let page = doc
        .pages()
        .get(idx)
        .map_err(|_| "Cannot open the shape page".to_owned())?;
    let longest = f64::from(page.width().value.max(page.height().value)).max(1.);
    let scale = LOUPE_PIXELS_PER_POINT.min(LOUPE_RASTER_CAP / longest);
    let width = (f64::from(page.width().value) * scale).round().max(1.) as i32;
    let height = (f64::from(page.height().value) * scale).round().max(1.) as i32;
    let bitmap = page
        .render_with_config(
            &PdfRenderConfig::new()
                .set_target_width(width)
                .set_target_height(height),
        )
        .map_err(|_| "Cannot magnify the page".to_owned())?;
    Ok(bitmap.as_image().into_rgba8())
}

/// The circle of the magnified content under a loupe whose box is
/// `(x, y, w, h)`: the middle of the circle at twice the size, transparent
/// outside it. Returns it with the normalized square it covers.
fn loupe_image(
    page: &image::RgbaImage,
    (x, y, w, h): (f64, f64, f64, f64),
) -> (image::RgbaImage, (f64, f64, f64, f64)) {
    let (pw, ph) = (f64::from(page.width()), f64::from(page.height()));
    let radius = (w * pw).min(h * ph) / 2.;
    let (cx, cy) = ((x + w / 2.) * pw, (y + h / 2.) * ph);
    let side = ((radius * 2. / LOUPE_MAGNIFICATION).round() as u32).max(1);
    let half = f64::from(side) / 2.;
    let mut out = image::RgbaImage::new(side, side);
    for (px, py, pixel) in out.enumerate_pixels_mut() {
        let (dx, dy) = (f64::from(px) + 0.5 - half, f64::from(py) + 0.5 - half);
        if dx.hypot(dy) <= half {
            let sx = (cx + dx).floor().clamp(0., pw - 1.) as u32;
            let sy = (cy + dy).floor().clamp(0., ph - 1.) as u32;
            *pixel = *page.get_pixel(sx, sy);
        }
    }
    let (rx, ry) = (radius / pw, radius / ph);
    (out, (x + w / 2. - rx, y + h / 2. - ry, rx * 2., ry * 2.))
}

/// The page objects of one shape, in drawing order.
fn build_shape<'a>(
    doc: &PdfDocument<'a>,
    font: PdfFontToken,
    shape: &CanvasShape,
    visible: (f64, f64, f64, f64),
    quarters: u8,
    rendered: Option<&image::RgbaImage>,
    out: &mut Vec<PdfPageObject<'a>>,
) -> Result<(), String> {
    const FAILED: &str = "Cannot draw the shape";
    let failed = |_| FAILED.to_owned();
    // A point of the rendered page, normalized, in unrotated PDF points.
    let at = |x: f64, y: f64| point_in_box(x, y, visible, quarters);
    let (x, y, w, h) = shape.bounds();
    if shape.kind == ShapeKind::Loupe {
        let (pixels, (x, y, w, h)) = loupe_image(rendered.ok_or(FAILED)?, shape.bounds());
        let mut image = PdfPageImageObject::new(doc, &image::DynamicImage::ImageRgba8(pixels))
            .map_err(failed)?;
        // The unit image maps its corners onto the rendered square.
        let origin = at(x, y + h);
        let (right, up) = (at(x + w, y + h), at(x, y));
        image
            .apply_matrix(PdfMatrix::new(
                (right.0 - origin.0) as f32,
                (right.1 - origin.1) as f32,
                (up.0 - origin.0) as f32,
                (up.1 - origin.1) as f32,
                origin.0 as f32,
                origin.1 as f32,
            ))
            .map_err(failed)?;
        out.push(PdfPageObject::Image(image));
    }
    let color = markup::pdf_color(shape.color);
    let fill = shape.style.fill.map(markup::pdf_color);
    let stroke = (shape.style.width > 0).then_some(color);
    let width = Some(PdfPoints::new(f32::from(shape.style.width)));
    let paths =
        shape_paths_in_points(shape, visible, quarters).ok_or("Cannot read the page boxes")?;
    for path in paths {
        let object = match path {
            ShapePath::Rect { l, b, r, t } => PdfPagePathObject::new_rect(
                doc,
                PdfRect::new_from_values(b as f32, l as f32, t as f32, r as f32),
                stroke,
                width,
                fill,
            )
            .map_err(failed)?,
            ShapePath::Ellipse { cx, cy, rx, ry } => PdfPagePathObject::new_ellipse_at(
                doc,
                PdfPoints::new(cx as f32),
                PdfPoints::new(cy as f32),
                PdfPoints::new(rx as f32),
                PdfPoints::new(ry as f32),
                stroke,
                width,
                // The loupe's ring must not paint over its own image.
                fill.filter(|_| shape.kind != ShapeKind::Loupe),
            )
            .map_err(failed)?,
            ShapePath::Stroke { subpaths } => stroke_path_object(
                doc,
                &subpaths,
                color,
                PdfPoints::new(f32::from(shape.style.width.max(1))),
            )?,
            ShapePath::Polygon { points } => {
                let mut points = points.into_iter();
                let (x, y) = points.next().ok_or(FAILED)?;
                let mut object = PdfPagePathObject::new(
                    doc,
                    PdfPoints::new(x as f32),
                    PdfPoints::new(y as f32),
                    stroke,
                    width,
                    fill,
                )
                .map_err(failed)?;
                for (x, y) in points {
                    object
                        .line_to(PdfPoints::new(x as f32), PdfPoints::new(y as f32))
                        .map_err(failed)?;
                }
                object.close_path().map_err(failed)?;
                object
            }
        };
        out.push(PdfPageObject::Path(object));
    }
    if shape.kind != ShapeKind::Text {
        return Ok(());
    }
    // The page's size as rendered, in points.
    let (l, b, r, t) = visible;
    let (pw, ph) = if quarters % 2 == 1 {
        (t - b, r - l)
    } else {
        (r - l, t - b)
    };
    // Unit vectors along and up a line of text, in unrotated points.
    let unit = |from: (f64, f64), to: (f64, f64)| {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx.hypot(dy).max(1e-6);
        ((dx / length) as f32, (dy / length) as f32)
    };
    let along = unit(at(0., 0.), at(1., 0.));
    let up = unit(at(0., 1.), at(0., 0.));
    let size = f64::from(shape.style.font_size);
    for (line, words) in wrap_text(&shape.text, w * pw, h * ph, shape.style.font_size)
        .iter()
        .enumerate()
    {
        if words.trim().is_empty() {
            continue;
        }
        let mut text = PdfPageTextObject::new(doc, words, font, PdfPoints::new(size as f32))
            .map_err(failed)?;
        let baseline = TEXT_PADDING + size * (0.8 + TEXT_LINE_HEIGHT * line as f64);
        let origin = at(x + TEXT_PADDING / pw, y + baseline / ph);
        text.apply_matrix(PdfMatrix::new(
            along.0,
            along.1,
            up.0,
            up.1,
            origin.0 as f32,
            origin.1 as f32,
        ))
        .map_err(failed)?;
        text.set_fill_color(color).map_err(failed)?;
        out.push(PdfPageObject::Text(text));
    }
    Ok(())
}

/// Build one stroked path object containing each subpath separately (no
/// stray connecting lines across pen lifts). One-point strokes render as a
/// round dot via a tiny segment with round line caps.
fn stroke_path_object<'a>(
    doc: &PdfDocument<'a>,
    subpaths: &[Vec<(f64, f64)>],
    stroke: PdfColor,
    width: PdfPoints,
) -> Result<PdfPagePathObject<'a>, String> {
    let cleaned: Vec<Vec<(f64, f64)>> = subpaths
        .iter()
        .map(|subpath| {
            let mut pts: Vec<(f64, f64)> = subpath
                .iter()
                .filter(|p| p.0.is_finite() && p.1.is_finite())
                .copied()
                .collect();
            pts.dedup();
            pts
        })
        .filter(|pts| !pts.is_empty())
        .collect();
    let Some(first_subpath) = cleaned.first() else {
        return Err("The shape has no drawable stroke".to_owned());
    };
    let (start_x, start_y) = first_subpath[0];
    let mut object = PdfPagePathObject::new(
        doc,
        PdfPoints::new(start_x as f32),
        PdfPoints::new(start_y as f32),
        Some(stroke),
        Some(width),
        None,
    )
    .map_err(|_| "Cannot draw the shape".to_owned())?;
    let _ = object.set_line_cap(PdfPageObjectLineCap::Round);
    for (sub_idx, pts) in cleaned.iter().enumerate() {
        let (x0, y0) = pts[0];
        if sub_idx > 0 {
            object
                .move_to(PdfPoints::new(x0 as f32), PdfPoints::new(y0 as f32))
                .map_err(|_| "Cannot draw the shape".to_owned())?;
        }
        if pts.len() == 1 {
            // A tiny segment with a round cap renders a visible dot of
            // diameter `width`.
            object
                .line_to(PdfPoints::new(x0 as f32 + 0.01), PdfPoints::new(y0 as f32))
                .map_err(|_| "Cannot draw the shape".to_owned())?;
        } else {
            for &(x, y) in pts.iter().skip(1) {
                object
                    .line_to(PdfPoints::new(x as f32), PdfPoints::new(y as f32))
                    .map_err(|_| "Cannot draw the shape".to_owned())?;
            }
        }
    }
    Ok(object)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Dictionary, Document, Object, Stream, dictionary};

    fn blank_pdf_with_rotation(rotate: i64) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let content = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "Contents" => content,
            "Rotate" => rotate,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page.into()],
                "Count" => 1,
            }),
        );
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", root);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).expect("save");
        bytes
    }

    fn on_engine_thread(body: fn(&Pdfium)) {
        let Ok(worker) = ensure_engine() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        worker
            .tx
            .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                let _ = tx.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || body(pdfium),
                )));
            })))
            .expect("PDF worker is running");
        if let Err(panic) = rx.recv().expect("PDF worker answered") {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn stroke_path_object_separates_subpaths_and_renders_dots() {
        on_engine_thread(|pdfium| {
            let mut doc = pdfium.create_new_pdf().expect("new doc");
            let subpaths = vec![
                vec![(10.0, 20.0), (40.0, 20.0)],
                vec![(80.0, 90.0), (110.0, 95.0)],
                vec![(150.0, 120.0)],
            ];
            let obj = stroke_path_object(
                &doc,
                &subpaths,
                PdfColor::new(0, 0, 0, 255),
                PdfPoints::new(2.0),
            )
            .expect("path");
            // Note: pdfium-render's `PdfPagePathObject::new` emits an extra
            // duplicate MoveTo at the initial point, so deduplicate
            // consecutive identical MoveTo segments before asserting.
            let mut moves = Vec::new();
            let mut lines = Vec::new();
            for seg in obj.segments().iter() {
                match seg.segment_type() {
                    PdfPathSegmentType::MoveTo => {
                        let pt = (seg.x().value, seg.y().value);
                        if moves.last() != Some(&pt) {
                            moves.push(pt);
                        }
                    }
                    PdfPathSegmentType::LineTo => {
                        lines.push((seg.x().value, seg.y().value));
                    }
                    _ => {}
                }
            }
            assert_eq!(moves.len(), 3, "each stroke starts with MoveTo: {moves:?}");
            assert_eq!(lines.len(), 3, "two strokes + one dot segment: {lines:?}");
            assert!((moves[1].0 - 80.0).abs() < 0.01 && (moves[1].1 - 90.0).abs() < 0.01);
            assert!((moves[2].0 - 150.0).abs() < 0.01 && (moves[2].1 - 120.0).abs() < 0.01);
            assert!(lines[2].0 > 150.0, "1-point dot emits a visible segment");
            let _ = doc.pages_mut().create_page_at_end(PdfPagePaperSize::a4());
        });
    }

    #[test]
    fn apply_shape_mutation_rotates_signatures_and_overlays() {
        on_engine_thread(|pdfium| {
            let bytes = blank_pdf_with_rotation(90);
            let mut doc = pdfium.load_pdf_from_byte_slice(&bytes, None).expect("load");
            let placement =
                SignaturePlacement::new("sig1".to_owned(), (0.1, 0.2, 0.4, 0.1)).unwrap();
            let ink = SignatureContent::Ink {
                strokes: vec![vec![(0.0, 0.0), (1.0, 0.0)]],
                aspect: 4.0,
            };
            let typed = SignatureContent::Typed {
                text: "Ada".to_owned(),
                font: omni_core::pdf_signature::SignatureFont::TimesItalic,
            };
            let typed_placement =
                SignaturePlacement::new("sig2".to_owned(), (0.1, 0.4, 0.4, 0.1)).unwrap();
            let mut overlay = omni_core::pdf_forms::FormFieldOverlay::new((0.1, 0.6, 0.4, 0.05))
                .expect("overlay");
            overlay.text = "Note".to_owned();
            apply_shape_mutation(
                &mut doc,
                0,
                0,
                &[],
                &[placement, typed_placement],
                &[ink, typed],
                &[],
                &[overlay],
            )
            .expect("bake");
            let page = doc.pages().get(0).expect("page");
            let objs: Vec<_> = page.objects().iter().collect();
            assert_eq!(objs.len(), 3, "overlay + ink + typed");

            // On a 90° CW rotated page, rendered +x (left-to-right) maps to
            // unrotated +y (vertical), so the horizontal ink stroke has dx ~ 0
            // and dy > 0.
            let ink_obj = objs[1].as_path_object().expect("ink path");
            let ink_segs = ink_obj.segments();
            let segs: Vec<_> = ink_segs.iter().collect();
            let (x0, y0) = (segs[0].x().value, segs[0].y().value);
            let (x1, y1) = (segs[1].x().value, segs[1].y().value);
            assert!(
                (x1 - x0).abs() < 0.5 && (y1 - y0) > 100.0,
                "horizontal rendered stroke must point along unrotated +y: ({x0},{y0}) -> ({x1},{y1})"
            );

            // Both the typed signature and the flat-form overlay text must be
            // rotated 90° CCW in unrotated coordinates (matrix.a ~ 0, matrix.b > 0).
            let overlay_matrix = objs[0].matrix().expect("overlay matrix");
            assert!(
                overlay_matrix.a().abs() < 0.01 && overlay_matrix.b() > 0.5,
                "overlay matrix should follow 90° rotation: {overlay_matrix:?}"
            );
            let typed_matrix = objs[2].matrix().expect("typed matrix");
            assert!(
                typed_matrix.a().abs() < 0.01 && typed_matrix.b() > 0.01,
                "typed signature matrix should follow 90° rotation: {typed_matrix:?}"
            );
        });
    }
}
