//! Normalize Page Sizes (#597, also used by Merge): pure placement arithmetic
//! and the `lopdf` rewrite that applies it. Content is scaled, never redrawn.

use std::collections::HashSet;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageSize {
    /// The first page of the document, as displayed.
    MatchFirst,
    A4,
    Letter,
}

pub const PAGE_SIZES: [(PageSize, &str); 3] = [
    (PageSize::MatchFirst, "Match First Page"),
    (PageSize::A4, "A4"),
    (PageSize::Letter, "US Letter"),
];

/// Uniform scale then translation, in PDF points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The new page, unrotated.
    pub size: (f64, f64),
    pub scale: f64,
    pub offset: (f64, f64),
}

impl Placement {
    pub fn point(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x * self.scale + self.offset.0,
            y * self.scale + self.offset.1,
        )
    }
}

fn swapped((w, h): (f64, f64), quarters: i64) -> (f64, f64) {
    if quarters.rem_euclid(2) == 1 {
        (h, w)
    } else {
        (w, h)
    }
}

/// Fit the `visible` box of a page turned `quarters` onto `size`, centered.
/// A4 and Letter keep the page's portrait or landscape orientation; `first`
/// is the displayed size of the first page.
pub fn placement(
    visible: (f64, f64, f64, f64),
    quarters: i64,
    size: PageSize,
    first: (f64, f64),
) -> Placement {
    let (l, b, r, t) = visible;
    let (w, h) = ((r - l).max(1.), (t - b).max(1.));
    let shown = swapped((w, h), quarters);
    let paper = |(pw, ph): (f64, f64)| {
        if shown.0 > shown.1 {
            (ph, pw)
        } else {
            (pw, ph)
        }
    };
    let target = match size {
        PageSize::MatchFirst => first,
        PageSize::A4 => paper((595.276, 841.89)),
        PageSize::Letter => paper((612., 792.)),
    };
    let target = swapped(target, quarters);
    let scale = (target.0 / w).min(target.1 / h);
    Placement {
        size: target,
        scale,
        offset: (
            (target.0 - w * scale) / 2. - l * scale,
            (target.1 - h * scale) / 2. - b * scale,
        ),
    }
}

fn number(doc: &Document, object: &Object) -> Option<f64> {
    let object = doc.dereference(object).ok()?.1;
    object.as_float().ok().map(f64::from)
}

fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut at = page;
    let mut seen = HashSet::new();
    while seen.insert(at) {
        let node = doc.get_dictionary(at).ok()?;
        if let Ok(value) = node.get(key) {
            return doc.dereference(value).ok().map(|(_, v)| v);
        }
        at = node.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

fn rectangle(doc: &Document, object: &Object) -> Option<(f64, f64, f64, f64)> {
    let v: Vec<f64> = doc
        .dereference(object)
        .ok()?
        .1
        .as_array()
        .ok()?
        .iter()
        .filter_map(|n| number(doc, n))
        .collect();
    let [a, b, c, d] = v[..] else {
        return None;
    };
    Some((a.min(c), b.min(d), a.max(c), b.max(d)))
}

/// The part of a page that shows, and its quarter turns.
fn visible(doc: &Document, page: ObjectId) -> ((f64, f64, f64, f64), i64) {
    let boxed = |key| inherited(doc, page, key).and_then(|o| rectangle(doc, o));
    let media = boxed(b"MediaBox").unwrap_or((0., 0., 612., 792.));
    let shown = boxed(b"CropBox")
        .map(|c| {
            (
                c.0.max(media.0),
                c.1.max(media.1),
                c.2.min(media.2),
                c.3.min(media.3),
            )
        })
        .filter(|c| c.0 < c.2 && c.1 < c.3)
        .unwrap_or(media);
    let turns = inherited(doc, page, b"Rotate")
        .and_then(|o| o.as_i64().ok())
        .unwrap_or(0)
        / 90;
    (shown, turns)
}

fn array(values: impl IntoIterator<Item = f64>) -> Object {
    Object::Array(values.into_iter().map(|v| (v as f32).into()).collect())
}

/// Move an annotation's rectangle and point lists with its page.
fn move_annotation(doc: &Document, annotation: &Dictionary, at: Placement) -> Dictionary {
    let mut moved = annotation.clone();
    for key in [&b"Rect"[..], b"QuadPoints", b"L", b"Vertices"] {
        let Some(values) = annotation
            .get(key)
            .ok()
            .and_then(|o| doc.dereference(o).ok())
            .and_then(|(_, o)| o.as_array().ok())
        else {
            continue;
        };
        let values: Vec<f64> = values.iter().filter_map(|n| number(doc, n)).collect();
        let points = values.chunks_exact(2).flat_map(|p| {
            let (x, y) = at.point(p[0], p[1]);
            [x, y]
        });
        moved.set(key, array(points));
    }
    moved
}

/// Resize the zero-based `indices` of `doc` to `size`.
pub fn normalize(doc: &mut Document, indices: &[usize], size: PageSize) -> Result<(), String> {
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let first = pages.first().ok_or("This PDF has no pages")?;
    let (shown, turns) = visible(doc, *first);
    let first = swapped((shown.2 - shown.0, shown.3 - shown.1), turns);
    let mut moved = HashSet::new();
    for &index in indices {
        let id = *pages.get(index).ok_or("A page is out of range")?;
        let (shown, turns) = visible(doc, id);
        let at = placement(shown, turns, size, first);
        let (l, b, r, t) = shown;
        // Clip to what showed, so cropped-away content stays hidden.
        let open = format!(
            "q {:.6} 0 0 {:.6} {:.4} {:.4} cm {l:.4} {b:.4} {:.4} {:.4} re W n\n",
            at.scale,
            at.scale,
            at.offset.0,
            at.offset.1,
            r - l,
            t - b,
        );
        let open = doc.add_object(Stream::new(Dictionary::new(), open.into_bytes()));
        let close = doc.add_object(Stream::new(Dictionary::new(), b"\nQ".to_vec()));
        let mut contents = vec![Object::Reference(open)];
        contents.extend(doc.get_page_contents(id).into_iter().map(Object::Reference));
        contents.push(close.into());
        let annotations: Vec<ObjectId> = inherited(doc, id, b"Annots")
            .and_then(|a| a.as_array().ok())
            .map(|a| a.iter().filter_map(|o| o.as_reference().ok()).collect())
            .unwrap_or_default();
        for annotation in annotations {
            if moved.insert(annotation)
                && let Ok(found) = doc.get_dictionary(annotation)
            {
                let replaced = move_annotation(doc, found, at);
                doc.objects.insert(annotation, Object::Dictionary(replaced));
            }
        }
        let page = doc
            .get_dictionary_mut(id)
            .map_err(|_| "Cannot read a page")?;
        page.set("Contents", contents);
        page.set("MediaBox", array([0., 0., at.size.0, at.size.1]));
        // Overrides an inherited box; the trim boxes described the old page.
        page.set("CropBox", array([0., 0., at.size.0, at.size.1]));
        for key in [&b"BleedBox"[..], b"TrimBox", b"ArtBox"] {
            page.remove(key);
        }
    }
    Ok(())
}

/// [`normalize`] over a serialized document.
pub fn normalize_bytes(bytes: &[u8], indices: &[usize], size: PageSize) -> Result<Vec<u8>, String> {
    let mut doc = Document::load_mem(bytes).map_err(|_| "Cannot safely resize this PDF")?;
    normalize(&mut doc, indices, size)?;
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|_| "Cannot resize the pages")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_proportionally_centers_and_keeps_orientation() {
        let at = placement((0., 0., 300., 300.), 0, PageSize::Letter, (1., 1.));
        assert_eq!(at.size, (612., 792.));
        assert_eq!(at.scale, 2.04);
        assert_eq!(at.offset, (0., 90.));
        // A portrait box turned a quarter shows as landscape.
        let at = placement((0., 0., 612., 792.), 1, PageSize::Letter, (1., 1.));
        assert_eq!((at.size, at.scale), ((612., 792.), 1.));
        let at = placement(
            (10., 10., 110., 210.),
            0,
            PageSize::MatchFirst,
            (200., 400.),
        );
        assert_eq!((at.size, at.scale), ((200., 400.), 2.));
        assert_eq!(at.point(10., 10.), (0., 0.));
        assert_eq!(at.point(110., 210.), (200., 400.));
    }
}
