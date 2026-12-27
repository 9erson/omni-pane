//! Worker-side text-markup annotation edits (#442): creation, editing,
//! recoloring, deletion, sidebar extraction and flattened-copy baking, all
//! running on the pdfium worker thread.
//!
//! Like the crop mutation, every edit is staged against the whole-document
//! byte snapshot the worker already keeps for undo: the staged result is
//! reopened and swapped in only after it succeeds, so a failed write never
//! changes the open document and page edits and annotations share one
//! history. `pdfium` cannot round-trip annotation writes through its file
//! API here, so everything serializes through the same
//! `save_to_bytes` pipeline the page edits and the permissions writer use.

use super::*;
use omni_core::pdf_markup::{
    AnnotationInfo, DEFAULT_COLOR, MarkupColor, MarkupKind, markup_quads_in_points,
    note_anchor_in_points,
};

/// One viewer-side markup edit (#442), addressed by `(page, annotation
/// index)` like the pure [`omni_core::pdf_edit::PdfEditOp`] markup ops.
/// The geometry the pure op can't carry — the selection's normalized line
/// rectangles and a note's normalized anchor point — travels here.
#[derive(Clone, Debug)]
pub(super) enum AnnotationEdit {
    Add {
        page: u32,
        kind: MarkupKind,
        color: MarkupColor,
        contents: String,
        author: Option<String>,
        /// Normalized `(x, y, w, h)` line rectangles for text-anchored
        /// kinds; empty for notes.
        quads: Vec<(f32, f32, f32, f32)>,
        /// Normalized `(x, y)` anchor for notes; ignored otherwise.
        anchor: (f32, f32),
    },
    EditText {
        page: u32,
        index: u32,
        contents: String,
    },
    Recolor {
        page: u32,
        index: u32,
        color: MarkupColor,
    },
    Delete {
        page: u32,
        index: u32,
    },
}

impl AnnotationEdit {
    /// The page the edit acts on, for the worker's page lookup.
    fn page(&self) -> u32 {
        match self {
            AnnotationEdit::Add { page, .. }
            | AnnotationEdit::EditText { page, .. }
            | AnnotationEdit::Recolor { page, .. }
            | AnnotationEdit::Delete { page, .. } => *page,
        }
    }
}

pub(super) fn pdf_color(color: MarkupColor) -> PdfColor {
    PdfColor::new(color.r, color.g, color.b, 255)
}

/// The visible page box `(l, b, r, t)` in unrotated PDF points: the crop
/// box when the page defines one, else the media box.
pub(super) fn visible_box(page: &PdfPage<'_>) -> Result<(f64, f64, f64, f64), String> {
    let boundaries = page.boundaries();
    let rect = boundaries
        .crop()
        .ok()
        .or_else(|| boundaries.media().ok())
        // A box inherited from the page tree is only visible through the
        // resolved bounding box.
        .or_else(|| boundaries.bounding().ok())
        .ok_or("Cannot read the page boxes")?;
    Ok(box_points(&rect.bounds))
}

/// The colour an annotation shows.
///
/// pdfium-render's own `stroke_color` must not be asked once an annotation has
/// an appearance stream: it then passes the annotation to PDFium as if it were
/// a page object, which reads foreign memory and crashes on Linux. The colour
/// of what the stream draws is the one on the page anyway.
fn annotation_color(annotation: &PdfPageAnnotation<'_>) -> Option<MarkupColor> {
    let objects = annotation.objects();
    let color = if objects.is_empty() {
        annotation.stroke_color().ok()?
    } else {
        objects
            .iter()
            .filter_map(|object| {
                let path = object.as_path_object()?;
                // A highlight is filled, and a line is stroked.
                match path.is_stroked() {
                    Ok(true) => path.stroke_color().ok(),
                    _ => path.fill_color().ok(),
                }
            })
            .next()?
    };
    Some(MarkupColor {
        r: color.red(),
        g: color.green(),
        b: color.blue(),
    })
}

/// Extract every markup annotation in the document for the Highlights &
/// Notes sidebar (#442). Long documents are honestly truncated: the walk
/// stops at the first 512 pages or 1024 annotations it sees.
pub(super) fn extract_annotations_in_worker(doc: &PdfDocument<'_>) -> Vec<AnnotationInfo> {
    const PAGE_CAP: usize = 512;
    const PER_PAGE_CAP: usize = 256;
    const TOTAL_CAP: usize = 1024;
    let mut out = Vec::new();
    let count = usize::from(doc.pages().len()).min(PAGE_CAP);
    for i in 0..count {
        let Ok(page) = doc.pages().get(u16::try_from(i).unwrap_or(u16::MAX)) else {
            continue;
        };
        for (index, annotation) in page.annotations().iter().enumerate().take(PER_PAGE_CAP) {
            let kind = match annotation.annotation_type() {
                PdfPageAnnotationType::Highlight => MarkupKind::Highlight,
                PdfPageAnnotationType::Underline => MarkupKind::Underline,
                PdfPageAnnotationType::Strikeout => MarkupKind::Strikeout,
                PdfPageAnnotationType::Text => MarkupKind::Note,
                _ => continue,
            };
            let color = annotation_color(&annotation).unwrap_or(DEFAULT_COLOR);
            out.push(AnnotationInfo {
                page: i as u32,
                index: index as u32,
                kind,
                contents: annotation.contents().unwrap_or_default(),
                author: annotation.creator(),
                color,
            });
            if out.len() >= TOTAL_CAP {
                return out;
            }
        }
    }
    out
}

/// Apply one markup edit to `doc`. The caller stages the edit on a copy of
/// the document's own bytes first (see `mutate_document_in_worker`), so a
/// failure here never leaves a half-written annotation behind.
pub(super) fn apply_annotation_edit(
    doc: &mut PdfDocument<'_>,
    edit: &AnnotationEdit,
) -> Result<(), String> {
    let page_index =
        u16::try_from(edit.page()).map_err(|_| "Page index out of bounds".to_owned())?;
    let mut page = doc
        .pages_mut()
        .get(page_index)
        .map_err(|_| "Cannot open the markup page".to_owned())?;
    let quarters = rotation_quarters(page.rotation().map_err(|_| "Invalid page rotation")?);
    let visible = visible_box(&page)?;
    let annotations = page.annotations_mut();
    match edit {
        AnnotationEdit::Add {
            kind,
            color,
            contents,
            author,
            quads,
            anchor,
            ..
        } => match kind {
            MarkupKind::Note => {
                let (x, y) = note_anchor_in_points(anchor.0, anchor.1, visible, quarters)
                    .ok_or("Cannot place the note on this page")?;
                let mut note = annotations
                    .create_text_annotation(contents)
                    .map_err(|_| "Cannot create the note".to_owned())?;
                note.set_position(PdfPoints::new(x as f32), PdfPoints::new(y as f32))
                    .map_err(|_| "Cannot place the note".to_owned())?;
                note.set_stroke_color(pdf_color(*color))
                    .map_err(|_| "Cannot color the note".to_owned())?;
                if let Some(author) = author {
                    note.set_creator(author)
                        .map_err(|_| "Cannot set the note author".to_owned())?;
                }
                Ok(())
            }
            kind @ (MarkupKind::Highlight | MarkupKind::Underline | MarkupKind::Strikeout) => {
                if quads.is_empty() {
                    return Err(format!("Select text before applying the {kind}"));
                }
                let points = markup_quads_in_points(quads, visible, quarters)
                    .ok_or("Cannot read the page boxes")?;
                let (mut l, mut b, mut r, mut t) = points[0];
                for &(ql, qb, qr, qt) in &points[1..] {
                    l = l.min(ql);
                    b = b.min(qb);
                    r = r.max(qr);
                    t = t.max(qt);
                }
                // pdfium-render types each markup kind as its own struct,
                // so the shared configuration and the quad attachment run
                // through these two generic helpers per creation.
                fn configure<T: PdfPageAnnotationCommon>(
                    annotation: &mut T,
                    color: MarkupColor,
                    contents: &str,
                    author: Option<&String>,
                    overall: (f64, f64, f64, f64),
                ) -> Result<(), String> {
                    let (l, b, r, t) = overall;
                    annotation
                        .set_position(PdfPoints::new(l as f32), PdfPoints::new(b as f32))
                        .map_err(|_| "Cannot position the markup".to_owned())?;
                    annotation
                        .set_width(PdfPoints::new((r - l) as f32))
                        .map_err(|_| "Cannot size the markup".to_owned())?;
                    annotation
                        .set_height(PdfPoints::new((t - b) as f32))
                        .map_err(|_| "Cannot size the markup".to_owned())?;
                    annotation
                        .set_stroke_color(pdf_color(color))
                        .map_err(|_| "Cannot color the markup".to_owned())?;
                    if let Some(author) = author {
                        annotation
                            .set_creator(author)
                            .map_err(|_| "Cannot set the markup author".to_owned())?;
                    }
                    // The selected text travels in the annotation's contents
                    // so the sidebar can show what was highlighted.
                    if !contents.is_empty() {
                        annotation
                            .set_contents(contents)
                            .map_err(|_| "Cannot set the markup text".to_owned())?;
                    }
                    Ok(())
                }
                fn attach_quads(
                    points: &mut PdfPageAnnotationAttachmentPoints<'_>,
                    quads: &[(f64, f64, f64, f64)],
                ) -> Result<(), String> {
                    for &(ql, qb, qr, qt) in quads {
                        points
                            .create_attachment_point_at_end(PdfQuadPoints::new_from_values(
                                ql as f32, qb as f32, qr as f32, qb as f32, qr as f32, qt as f32,
                                ql as f32, qt as f32,
                            ))
                            .map_err(|_| "Cannot anchor the markup".to_owned())?;
                    }
                    Ok(())
                }
                let author_ref = author.as_ref();
                match kind {
                    MarkupKind::Highlight => {
                        let mut annotation = annotations
                            .create_highlight_annotation()
                            .map_err(|_| format!("Cannot create the {kind}"))?;
                        configure(&mut annotation, *color, contents, author_ref, (l, b, r, t))?;
                        attach_quads(annotation.attachment_points_mut(), &points)?;
                    }
                    MarkupKind::Underline => {
                        let mut annotation = annotations
                            .create_underline_annotation()
                            .map_err(|_| format!("Cannot create the {kind}"))?;
                        configure(&mut annotation, *color, contents, author_ref, (l, b, r, t))?;
                        attach_quads(annotation.attachment_points_mut(), &points)?;
                    }
                    MarkupKind::Strikeout => {
                        let mut annotation = annotations
                            .create_strikeout_annotation()
                            .map_err(|_| format!("Cannot create the {kind}"))?;
                        configure(&mut annotation, *color, contents, author_ref, (l, b, r, t))?;
                        attach_quads(annotation.attachment_points_mut(), &points)?;
                    }
                    MarkupKind::Note => unreachable!("handled above"),
                }
                Ok(())
            }
        },
        AnnotationEdit::EditText {
            index, contents, ..
        } => {
            let mut annotation = annotations
                .get(*index as usize)
                .map_err(|_| "The annotation is gone — reopen the document".to_owned())?;
            annotation
                .set_contents(contents)
                .map_err(|_| "Cannot edit the annotation".to_owned())
        }
        AnnotationEdit::Recolor { index, color, .. } => {
            let mut annotation = annotations
                .get(*index as usize)
                .map_err(|_| "The annotation is gone — reopen the document".to_owned())?;
            // See `annotation_color`: with an appearance stream this would
            // write to foreign memory.
            if !annotation.objects().is_empty() {
                return Err("This annotation draws its own colour, which cannot be changed".into());
            }
            annotation
                .set_stroke_color(pdf_color(*color))
                .map_err(|_| "Cannot recolor the annotation".to_owned())
        }
        AnnotationEdit::Delete { index, .. } => {
            let annotation = annotations
                .get(*index as usize)
                .map_err(|_| "The annotation is gone — reopen the document".to_owned())?;
            annotations
                .delete_annotation(annotation)
                .map_err(|_| "Cannot delete the annotation".to_owned())
        }
    }
}
