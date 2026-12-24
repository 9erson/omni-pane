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

/// Replace a page's baked shape region with `shapes`: drop the previous
/// `tail` objects, then draw each shape as one path object. Runs on the
/// staged copy `mutate_document_in_worker` prepares, so a failure never
/// leaves a half-drawn tail behind.
pub(super) fn apply_shape_mutation(
    doc: &mut PdfDocument<'_>,
    page_index: u32,
    tail: usize,
    shapes: &[CanvasShape],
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
    // The stroked path objects (line shafts, arrow heads, ink) build
    // against the document's bindings, so they are pre-built before the
    // page is borrowed mutably; pdfium-render exposes no polyline
    // constructor on the page objects collection.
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
    // 3. Commit: with `Manual` strategy nothing regenerated along the
    //    way, and the save path serializes only regenerated content.
    page.regenerate_content()
        .map_err(|_| "Cannot regenerate the page content".to_owned())?;
    Ok(())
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
