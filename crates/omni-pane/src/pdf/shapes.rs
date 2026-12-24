//! Worker-side canvas shape baking (#443): every shape the session model
//! carries is baked into page content as exactly one vector path object,
//! appended after the page's own content.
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
use omni_core::pdf_markup::{CanvasShape, SHAPE_STROKE_POINTS, ShapePath, shape_paths_in_points};
use omni_core::pdf_redact::RedactionMark;
use omni_core::pdf_signature::{
    SignatureContent, SignaturePlacement, signature_strokes_in_points, typed_rect_in_points,
};

/// Replace a page's baked markup region (#443/#444) with `shapes`,
/// `signatures` and the pending redaction `marks`: drop the previous
/// `tail` objects, then draw each shape as one path object, each signature
/// as one page object and each mark as one opaque box — so the tail always
/// holds exactly `shapes.len() + signatures.len() + marks.len()` objects in
/// that order. Nothing under a mark is removed here: that happens only in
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
    // The stroked path objects (line shafts, arrow heads, ink, signature
    // ink) build against the document's bindings, so they are pre-built
    // before the page is borrowed mutably; pdfium-render exposes no
    // polyline constructor on the page objects collection.
    let mut strokes = Vec::new();
    for shape in shapes {
        let paths =
            shape_paths_in_points(shape, visible, quarters).ok_or("Cannot read the page boxes")?;
        let stroke = markup::pdf_color(shape.color);
        let width = PdfPoints::new(SHAPE_STROKE_POINTS as f32);
        for path in paths {
            if let ShapePath::Stroke { subpaths } = path {
                strokes.push(stroke_path_object(doc, &subpaths, stroke, width)?);
            }
        }
    }
    // Signature ink pre-builds the same way; typed signatures become text
    // objects sized to the placement rect (created, measured, then scaled
    // into it with one matrix). All pre-build against the document before
    // the page borrow below.
    let mut signature_objects: Vec<PdfPageObject<'_>> = Vec::new();
    for (placement, content) in signatures.iter().zip(contents.iter()) {
        let rect = omni_core::pdf_markup::markup_bounds_in_points(
            (
                placement.rect.0 as f32,
                placement.rect.1 as f32,
                placement.rect.2 as f32,
                placement.rect.3 as f32,
            ),
            visible,
            quarters,
        )
        .ok_or("Cannot read the page boxes")?;
        match content {
            SignatureContent::Ink { .. } => {
                let subpaths = signature_strokes_in_points(content, rect)
                    .ok_or("Cannot draw the signature")?;
                // Ink strokes are black, like a pen signature, at the
                // shape stroke width.
                let stroke = PdfColor::new(0, 0, 0, 255);
                let width = PdfPoints::new(SHAPE_STROKE_POINTS as f32);
                let object = stroke_path_object(doc, &subpaths, stroke, width)?;
                signature_objects.push(PdfPageObject::Path(object));
            }
            SignatureContent::Typed { .. } => {
                let (font_name, text, rect) =
                    typed_rect_in_points(content, rect).ok_or("Cannot draw the signature")?;
                let _ = font_name;
                let (l, b, r, t) = rect;
                let height = (t - b).max(1.);
                // Load the slanted built-in font, then create the text
                // object at the rect's size and scale it to fit exactly.
                let token = {
                    let fonts = doc.fonts_mut();
                    fonts.new_built_in(signature_builtin_font(content))
                };
                let mut text_object =
                    PdfPageTextObject::new(doc, text, token, PdfPoints::new(height as f32))
                        .map_err(|_| "Cannot draw the signature".to_owned())?;
                // Measure the fresh object's bounds and build one matrix
                // mapping them exactly onto the placement rect.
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
                let (rw, rh) = (r - l, height);
                let matrix = PdfMatrix::new(
                    (rw / tw) as f32,
                    0.,
                    0.,
                    (rh / th) as f32,
                    (l - (rw / tw) * bl_x) as f32,
                    (b - (rh / th) * bl_y) as f32,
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
    let mut signature_objects = signature_objects.into_iter();
    let mut strokes = strokes.into_iter();
    // One page handle for the whole mutation: with `Manual` regeneration
    // every step lands in the same object list, and the explicit
    // regeneration at the end commits it (see the module comment).
    let mut page = doc
        .pages_mut()
        .get(idx)
        .map_err(|_| "Cannot open the shape page".to_owned())?;
    page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
    // 1. Drop the previously baked shape objects, descending so removing
    //    one never shifts a later index.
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
    // 2. Draw the fresh list, one path object per shape, appended so the
    //    tail invariant holds for the next write.
    for shape in shapes {
        let paths =
            shape_paths_in_points(shape, visible, quarters).ok_or("Cannot read the page boxes")?;
        let stroke = markup::pdf_color(shape.color);
        let width = PdfPoints::new(SHAPE_STROKE_POINTS as f32);
        for path in paths {
            match path {
                ShapePath::Rect { l, b, r, t } => {
                    page.objects_mut()
                        .create_path_object_rect(
                            PdfRect::new_from_values(b as f32, l as f32, t as f32, r as f32),
                            Some(stroke),
                            Some(width),
                            None,
                        )
                        .map_err(|_| "Cannot draw the shape".to_owned())?;
                }
                ShapePath::Ellipse { cx, cy, rx, ry } => {
                    page.objects_mut()
                        .create_path_object_ellipse_at(
                            PdfPoints::new(cx as f32),
                            PdfPoints::new(cy as f32),
                            PdfPoints::new(rx as f32),
                            PdfPoints::new(ry as f32),
                            Some(stroke),
                            Some(width),
                            None,
                        )
                        .map_err(|_| "Cannot draw the shape".to_owned())?;
                }
                ShapePath::Stroke { .. } => {
                    // Pre-built above, in path order.
                    let object = strokes.next().ok_or("Cannot draw the shape")?;
                    page.objects_mut()
                        .add_path_object(object)
                        .map_err(|_| "Cannot draw the shape".to_owned())?;
                }
            }
        }
    }
    // 2b. Draw the signatures after the shapes, one object per placement,
    //     keeping the tail invariant for the next write.
    for _ in signatures {
        let object = signature_objects
            .next()
            .ok_or("Cannot draw the signature")?;
        page.objects_mut()
            .add_object(object)
            .map_err(|_| "Cannot draw the signature".to_owned())?;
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
    // 2d. Draw each flat-form overlay as one text object (#446) — the
    //     typed value on the detected blank, one object per overlay so
    //     the tail invariant holds. An overlay with no text yet still
    //     owns one (blank) object so removal arithmetic stays exact.
    for overlay in overlays {
        let (x, y, w, h) = overlay.rect;
        let (l, b, _, t) = omni_core::pdf_forms::form_rect_in_points(
            (x as f32, y as f32, w as f32, h as f32),
            visible,
            quarters,
        )
        .ok_or("Cannot read the page boxes")?;
        let height = (t - b).max(1.);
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
        // Fresh text objects sit at the origin: one translation matrix
        // walks them onto the overlay rect's bottom-left corner.
        let quad = text_object
            .bounds()
            .map_err(|_| "Cannot measure the form field".to_owned())?;
        let (bl_x, bl_y) = (f64::from(quad.left().value), f64::from(quad.bottom().value));
        text_object
            .apply_matrix(PdfMatrix::new(
                1.0,
                0.0,
                0.0,
                1.0,
                (l - bl_x) as f32,
                (b - bl_y) as f32,
            ))
            .map_err(|_| "Cannot place the form field".to_owned())?;
        text_object
            .set_fill_color(PdfColor::new(20, 40, 90, 255))
            .map_err(|_| "Cannot color the form field".to_owned())?;
        page.objects_mut()
            .add_text_object(text_object)
            .map_err(|_| "Cannot bake the form field".to_owned())?;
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

/// Build one stroked polyline path object from sub-paths, skipping
/// degenerate one-point sub-paths and consecutive duplicates. The arrow
/// head's strokes start where the shaft ends, so a single contiguous
/// polyline draws the whole shape identically.
fn stroke_path_object<'a>(
    doc: &PdfDocument<'a>,
    subpaths: &[Vec<(f64, f64)>],
    stroke: PdfColor,
    width: PdfPoints,
) -> Result<PdfPagePathObject<'a>, String> {
    let mut points: Vec<(f64, f64)> = subpaths
        .iter()
        .flatten()
        .filter(|p| p.0.is_finite() && p.1.is_finite())
        .copied()
        .collect();
    points.dedup();
    let Some(&(start_x, start_y)) = points.first() else {
        return Err("The shape has no drawable stroke".to_owned());
    };
    let mut object = PdfPagePathObject::new(
        doc,
        PdfPoints::new(start_x as f32),
        PdfPoints::new(start_y as f32),
        Some(stroke),
        Some(width),
        None,
    )
    .map_err(|_| "Cannot draw the shape".to_owned())?;
    for &(x, y) in points.iter().skip(1) {
        object
            .line_to(PdfPoints::new(x as f32), PdfPoints::new(y as f32))
            .map_err(|_| "Cannot draw the shape".to_owned())?;
    }
    Ok(object)
}
