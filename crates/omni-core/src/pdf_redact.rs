//! Pure, GPUI-free redaction model (#445): the pending redaction mark, its
//! validation, the overlap test the worker's scrub uses to decide which
//! page objects die, and the region/page counts the confirmation dialog
//! names before anything is destroyed.
//!
//! Redaction marks live in the same normalized page space (`0.0..=1.0`,
//! `y` from the top) as the canvas shapes (#443) and signature placements
//! (#444), so every conversion reuses [`crate::pdf_markup`]'s helpers and
//! the marks ride page moves, rotations and undo exactly like the other
//! baked markup. Nothing here touches pdfium: the worker side
//! (`omni_pane::pdf::redact`) applies the marks through the staged-write
//! pipeline.

use crate::pdf_markup::markup_bounds_in_points;
use lopdf::{Dictionary, Document, Object, ObjectId, content::Content};
use std::collections::HashSet;

/// One pending redaction mark (#445): a rectangular region of one page,
/// normalized `(x, y, w, h)` from the top left. Before its confirmed save
/// the mark is session-only state — an undoable preview — and the save
/// turns it into destroyed content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RedactionMark {
    pub rect: (f64, f64, f64, f64),
}

// Every coordinate enters through `RedactionMark::new`, which rejects
// non-finite values and clamps into the page, so the derived `PartialEq`
// never compares NaNs.
impl Eq for RedactionMark {}

/// The smallest redaction region the mark gesture accepts, in normalized
/// page units — a click is not a redaction, and a sliver would not cover
/// the text it means to destroy.
pub const MIN_REDACTION_EXTENT: f64 = 0.005;

/// The most redaction marks one page may carry (#445), mirroring the
/// per-page caps of the other baked markup.
pub const MAX_REDACTIONS_PER_PAGE: usize = 128;

impl RedactionMark {
    /// Validate a drag rectangle: finite, big enough on both axes, and
    /// clamped into the page. Out-of-page drags clamp; degenerate or
    /// non-finite ones refuse.
    pub fn new(rect: (f64, f64, f64, f64)) -> Option<Self> {
        let (x, y, w, h) = rect;
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            return None;
        }
        let x = x.clamp(0., 1.);
        let y = y.clamp(0., 1.);
        let w = w.min(1. - x);
        let h = h.min(1. - y);
        if w < MIN_REDACTION_EXTENT || h < MIN_REDACTION_EXTENT {
            return None;
        }
        Some(Self { rect: (x, y, w, h) })
    }

    /// The same region after the page turns `quarter_turns` clockwise.
    pub fn rotated(self, quarter_turns: i32) -> Self {
        let (mut x, mut y, mut w, mut h) = self.rect;
        for _ in 0..quarter_turns.rem_euclid(4) {
            (x, y, w, h) = (1. - y - h, x, h, w);
        }
        Self {
            rect: (x.max(0.), y.max(0.), w, h),
        }
    }

    /// The normalized bounds `(x0, y0, x1, y1)` from the top left.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        (
            self.rect.0,
            self.rect.1,
            self.rect.0 + self.rect.2,
            self.rect.1 + self.rect.3,
        )
    }

    /// Whether a normalized page point falls inside the mark (with a
    /// tolerance), for selection hit-testing.
    pub fn hit(&self, point: (f64, f64), tolerance: f64) -> bool {
        let (x0, y0, x1, y1) = self.bounds();
        point.0 >= x0 - tolerance
            && point.0 <= x1 + tolerance
            && point.1 >= y0 - tolerance
            && point.1 <= y1 + tolerance
    }

    /// The mark as an unrotated PDF-point rectangle `(l, b, r, t)` inside
    /// the page's visible box, undoing the page's rotation — the frame the
    /// worker scrubs and bakes in.
    pub fn points_in(
        &self,
        visible: (f64, f64, f64, f64),
        quarters: u8,
    ) -> Option<(f64, f64, f64, f64)> {
        let (x, y, w, h) = self.rect;
        markup_bounds_in_points((x as f32, y as f32, w as f32, h as f32), visible, quarters)
    }
}

/// Whether a page object's bounding box `(l, b, r, t)` in PDF points
/// intersects any redaction rectangle. `pad` grows each redaction rect by
/// that many points on every side before the test, so a text object whose
/// tight bounds sit a hair outside the dragged region still dies — a
/// redaction that leaves a surviving glyph edge is a leak. Partial overlap
/// is enough: any object a redaction touches is scrubbed whole.
pub fn object_intersects_redactions(
    object: (f64, f64, f64, f64),
    redactions: &[(f64, f64, f64, f64)],
    pad: f64,
) -> bool {
    let (ol, ob, or_, ot) = object;
    if !(ol.is_finite() && ob.is_finite() && or_.is_finite() && ot.is_finite()) {
        return false;
    }
    redactions.iter().any(|&(l, b, r, t)| {
        let (l, b, r, t) = (l - pad, b - pad, r + pad, t + pad);
        ol < r && or_ > l && ob < t && ot > b
    })
}

/// How many redaction regions across how many pages a pending set carries,
/// in `(regions, pages)` — the numbers the confirmation dialog names.
/// `pages` counts only pages that carry at least one mark.
pub fn confirmation_summary(marks_per_page: &[usize]) -> (usize, usize) {
    let regions: usize = marks_per_page.iter().sum();
    let pages = marks_per_page.iter().filter(|&&n| n > 0).count();
    (regions, pages)
}

/// The byte-level half of the scrub (#445). Removing an object from a
/// page's content does not remove its data while a resource dictionary
/// still names it — and page trees commonly share one dictionary. Each page
/// (and each form XObject) gets its own dictionary naming only the XObjects
/// its content draws, page thumbnails and private app data are dropped, and
/// everything left unreachable is deleted before the bytes are written.
pub fn prune_unused_resources(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let fail = |_| "Cannot clean the redacted PDF · nothing was written".to_owned();
    let mut doc = Document::load_mem(bytes).map_err(fail)?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let mut visited = HashSet::new();
    let mut rebuilt = Vec::new();
    for &id in &pages {
        let resources = inherited_resources(&doc, id);
        let content = doc.get_page_content(id);
        let pruned = prune(&mut doc, &resources, &content, &mut visited)?;
        rebuilt.push((id, pruned));
    }
    for (id, resources) in rebuilt {
        let page = doc.get_dictionary_mut(id).map_err(fail)?;
        page.set("Resources", resources);
        page.remove(b"Thumb");
        page.remove(b"PieceInfo");
    }
    // The shared dictionaries on the page tree nodes are now dead weight.
    for object in doc.objects.values_mut() {
        if let Ok(dict) = object.as_dict_mut()
            && dict.has_type(b"Pages")
        {
            dict.remove(b"Resources");
        }
    }
    doc.prune_objects();
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|_| "Cannot write the redacted PDF".to_owned())?;
    Ok(out)
}

fn resolve_dict<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    doc.dereference(object).ok()?.1.as_dict().ok()
}

/// A page's effective resources: its own, else the nearest ancestor's.
fn inherited_resources(doc: &Document, page: ObjectId) -> Dictionary {
    let mut node = doc.get_dictionary(page).ok();
    for _ in 0..64 {
        let Some(dict) = node else { break };
        if let Some(found) = dict
            .get(b"Resources")
            .ok()
            .and_then(|r| resolve_dict(doc, r))
        {
            return found.clone();
        }
        node = dict.get(b"Parent").ok().and_then(|p| resolve_dict(doc, p));
    }
    Dictionary::new()
}

/// `resources` with its XObjects cut down to the ones `content` draws,
/// recursing into drawn forms. A form without resources of its own borrows
/// the caller's, so the names it draws are kept here too.
fn prune(
    doc: &mut Document,
    resources: &Dictionary,
    content: &[u8],
    visited: &mut HashSet<ObjectId>,
) -> Result<Dictionary, String> {
    let fail = || "Cannot read the page content · nothing was written".to_owned();
    let mut out = resources.clone();
    let Some(xobjects) = resources
        .get(b"XObject")
        .ok()
        .and_then(|x| resolve_dict(doc, x))
        .cloned()
    else {
        return Ok(out);
    };
    let mut kept = Dictionary::new();
    let mut queue = drawn_names(content).ok_or_else(fail)?;
    while let Some(name) = queue.pop() {
        if kept.has(&name) {
            continue;
        }
        let Ok(object) = xobjects.get(&name) else {
            continue;
        };
        kept.set(name, object.clone());
        let Ok(id) = object.as_reference() else {
            continue;
        };
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            continue;
        };
        if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Form".as_slice()) {
            continue;
        }
        let body = stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone());
        let own = stream
            .dict
            .get(b"Resources")
            .ok()
            .and_then(|r| resolve_dict(doc, r))
            .cloned();
        match own {
            None => queue.extend(drawn_names(&body).ok_or_else(fail)?),
            Some(own) if visited.insert(id) => {
                let pruned = prune(doc, &own, &body, visited)?;
                if let Ok(stream) = doc.get_object_mut(id).and_then(Object::as_stream_mut) {
                    stream.dict.set("Resources", pruned);
                }
            }
            Some(_) => {}
        }
    }
    out.set("XObject", kept);
    Ok(out)
}

/// The XObject names a content stream draws with `Do`.
fn drawn_names(content: &[u8]) -> Option<Vec<Vec<u8>>> {
    Some(
        Content::decode(content)
            .ok()?
            .operations
            .iter()
            .filter(|op| op.operator == "Do")
            .filter_map(|op| op.operands.first()?.as_name().ok().map(<[u8]>::to_vec))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_validation_refuses_degenerate_and_non_finite_rects() {
        assert!(RedactionMark::new((0.1, 0.1, 0.2, 0.2)).is_some());
        // A click is not a redaction.
        assert!(RedactionMark::new((0.1, 0.1, 0.0, 0.2)).is_none());
        assert!(RedactionMark::new((0.1, 0.1, 0.2, 0.0)).is_none());
        // Below the minimum extent on either axis.
        assert!(RedactionMark::new((0.1, 0.1, MIN_REDACTION_EXTENT / 2., 0.2)).is_none());
        assert!(RedactionMark::new((0.1, 0.1, 0.2, MIN_REDACTION_EXTENT / 2.)).is_none());
        // Non-finite input refuses outright.
        assert!(RedactionMark::new((0.1, f64::NAN, 0.2, 0.2)).is_none());
        assert!(RedactionMark::new((f64::INFINITY, 0.1, 0.2, 0.2)).is_none());
    }

    #[test]
    fn mark_validation_clamps_off_page_drags_into_the_page() {
        // A drag past the right/bottom edges clamps to the page bounds.
        let mark = RedactionMark::new((0.9, 0.9, 0.5, 0.5)).expect("clamped");
        let (x, y, w, h) = mark.rect;
        assert!((x - 0.9).abs() < 1e-9 && (y - 0.9).abs() < 1e-9);
        assert!((w - 0.1).abs() < 1e-9 && (h - 0.1).abs() < 1e-9);
        // Negative origins clamp to the page's top left, keeping the size.
        let mark = RedactionMark::new((-0.2, -0.3, 0.5, 0.5)).expect("clamped");
        assert_eq!(mark.rect, (0., 0., 0.5, 0.5));
        // The clamped rect never leaves the page.
        let (x, y, w, h) = mark.rect;
        assert!(x >= 0. && y >= 0. && x + w <= 1. && y + h <= 1.);
    }

    #[test]
    fn mark_hit_tests_with_tolerance() {
        let mark = RedactionMark::new((0.2, 0.2, 0.3, 0.3)).expect("valid");
        assert!(mark.hit((0.35, 0.35), 0.01));
        assert!(mark.hit((0.19, 0.35), 0.02), "tolerance reaches outside");
        assert!(!mark.hit((0.1, 0.1), 0.01));
    }

    #[test]
    fn object_intersection_is_partial_and_padded() {
        let redactions = [(0.2, 0.2, 0.3, 0.3)];
        // Convert to points on a 612×792 page for the overlap arithmetic.
        let page_w = 612.;
        let page_h = 792.;
        let to_points = |&(x, y, w, h): &(f64, f64, f64, f64)| {
            (
                x * page_w,
                (1. - y - h) * page_h,
                (x + w) * page_w,
                (1. - y) * page_h,
            )
        };
        let rects = [to_points(&redactions[0])];
        // Fully inside.
        let inside = (200., 450., 250., 500.);
        assert!(object_intersects_redactions(inside, &rects, 0.));
        // Reaching a fraction of a point past the redaction's left edge
        // (x = 122.4) counts as overlap (any touch scrubs whole).
        let edge = (0., 450., 123., 500.);
        assert!(object_intersects_redactions(edge, &rects, 0.));
        // Just short of the left edge — outside unpadded, inside a 4pt pad.
        let near = (0., 450., 120., 500.);
        assert!(!object_intersects_redactions(near, &rects, 0.));
        assert!(
            object_intersects_redactions(near, &rects, 4.),
            "pad reaches"
        );
        // Far away never intersects, however large the pad.
        let far = (0., 0., 50., 50.);
        assert!(!object_intersects_redactions(far, &rects, 4.));
        // Non-finite object bounds are skipped, never matched.
        assert!(!object_intersects_redactions(
            (f64::NAN, 0., 1., 1.),
            &rects,
            4.
        ));
    }

    #[test]
    fn confirmation_summary_counts_regions_and_non_empty_pages() {
        assert_eq!(confirmation_summary(&[]), (0, 0));
        assert_eq!(confirmation_summary(&[0, 0]), (0, 0));
        assert_eq!(confirmation_summary(&[2, 0, 3]), (5, 2));
    }

    #[test]
    fn mark_points_in_maps_through_page_rotation() {
        // An unrotated 612×792 page: the top-left-origin rect maps to
        // PDF points with the Y flip and no movement.
        let visible = (0., 0., 612., 792.);
        let mark = RedactionMark::new((0.1, 0.2, 0.3, 0.4)).expect("valid");
        let (l, b, r, t) = mark.points_in(visible, 0).expect("maps");
        assert!((l - 61.2).abs() < 1e-3);
        assert!((r - 244.8).abs() < 1e-3);
        assert!(
            (t - 792. * 0.8).abs() < 1e-3,
            "the 20%-down top edge lands at 80% of the height"
        );
        assert!(
            (b - 792. * 0.4).abs() < 1e-3,
            "the 60%-down bottom edge lands at 40% of the height"
        );
        // A 180°-rotated page flips the x axis only in point space (the y
        // flip is already baked into the normalized space).
        let (l, b, r, t) = mark.points_in(visible, 2).expect("maps");
        assert!(l < r && b < t);
        assert!((r - 612. * 0.9).abs() < 1e-3, "x mirrors");
        assert!((t - 792. * 0.6).abs() < 1e-3, "y unrotates");
        assert!((b - 792. * 0.2).abs() < 1e-3);
    }

    #[test]
    fn pruning_drops_undrawn_xobjects_shared_across_the_page_tree() {
        use lopdf::{Stream, dictionary};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let form = |doc: &mut Document, body: &str| {
            doc.add_object(Stream::new(
                dictionary! { "Type" => "XObject", "Subtype" => "Form" },
                body.as_bytes().to_vec(),
            ))
        };
        let used = form(&mut doc, "BT (keptbody) Tj ET");
        let unused = form(&mut doc, "BT (removedbody) Tj ET");
        let thumb = doc.add_object(Stream::new(dictionary! {}, b"thumbpixels".to_vec()));
        let content = doc.add_object(Stream::new(dictionary! {}, b"/A Do".to_vec()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content, "Thumb" => thumb,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "A" => used, "B" => unused },
                },
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let pruned = prune_unused_resources(&bytes).unwrap();
        let has = |needle: &str| pruned.windows(needle.len()).any(|w| w == needle.as_bytes());
        assert!(has("keptbody"));
        assert!(!has("removedbody"), "the undrawn form is gone");
        assert!(!has("thumbpixels"), "the thumbnail is gone");
    }
}
