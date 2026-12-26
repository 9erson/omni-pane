//! Attaching a content stream to a page: isolated by `q`/`Q`, over or under
//! what is already there, with its resources added to the page.

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use super::geometry::PageFrame;
use crate::pdf_markup_record::inherited;

/// The page's `/CropBox`, `/MediaBox` or other inherited box as
/// `[left, bottom, right, top]`.
pub(crate) fn page_box(doc: &Document, page: ObjectId, key: &[u8]) -> Option<[f64; 4]> {
    let array = inherited(doc, page, key)?.as_array().ok()?;
    let n: Vec<f64> = array
        .iter()
        .filter_map(|v| doc.dereference(v).ok()?.1.as_float().ok())
        .map(f64::from)
        .collect();
    (n.len() == 4).then(|| {
        [
            n[0].min(n[2]),
            n[1].min(n[3]),
            n[0].max(n[2]),
            n[1].max(n[3]),
        ]
    })
}

/// The page's visible box (`/CropBox` within `/MediaBox`) and `/Rotate`.
pub fn frame(doc: &Document, page: ObjectId) -> PageFrame {
    let boxed = |key: &[u8]| page_box(doc, page, key);
    let media = boxed(b"MediaBox").unwrap_or([0., 0., 612., 792.]);
    let bounds = boxed(b"CropBox")
        .map(|c| {
            [
                c[0].max(media[0]),
                c[1].max(media[1]),
                c[2].min(media[2]),
                c[3].min(media[3]),
            ]
        })
        .filter(|c| c[2] > c[0] && c[3] > c[1])
        .unwrap_or(media);
    let turn = inherited(doc, page, b"Rotate")
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0);
    PageFrame {
        bounds,
        quarters: (turn.rem_euclid(360) / 90) as u8,
    }
}

fn contents(doc: &Document, page: ObjectId) -> Vec<Object> {
    let Ok(dict) = doc.get_dictionary(page) else {
        return Vec::new();
    };
    match dict.get(b"Contents") {
        Ok(Object::Array(items)) => items.clone(),
        Ok(Object::Reference(id)) => match doc.get_object(*id) {
            Ok(Object::Array(items)) => items.clone(),
            _ => vec![Object::Reference(*id)],
        },
        _ => Vec::new(),
    }
}

/// How many `q` must precede, and `Q` follow, the existing content so it
/// cannot leak graphics state into the stamp.
fn balance(doc: &Document, page: ObjectId) -> (usize, usize) {
    let Ok(content) = lopdf::content::Content::decode(&doc.get_page_content(page)) else {
        return (1, 1);
    };
    let (mut depth, mut low) = (0i64, 0i64);
    for operation in content.operations {
        match operation.operator.as_str() {
            "q" => depth += 1,
            "Q" => depth -= 1,
            _ => {}
        }
        low = low.min(depth);
    }
    (1 + (-low) as usize, 1 + (depth - low) as usize)
}

/// What a stamp's operators refer to, by resource category.
pub type Resources<'a> = [(&'a str, Vec<(String, ObjectId)>)];

fn add_resources(doc: &mut Document, page: ObjectId, added: &Resources) -> Result<(), String> {
    let mut resources = inherited(doc, page, b"Resources")
        .and_then(|r| r.as_dict().ok())
        .cloned()
        .unwrap_or_default();
    for (category, entries) in added {
        if entries.is_empty() {
            continue;
        }
        let mut dict: Dictionary = resources
            .get(category.as_bytes())
            .ok()
            .and_then(|v| doc.dereference(v).ok())
            .and_then(|(_, v)| v.as_dict().ok())
            .cloned()
            .unwrap_or_default();
        for (name, id) in entries {
            dict.set(name.as_str(), Object::Reference(*id));
        }
        resources.set(*category, Object::Dictionary(dict));
    }
    page_dict(doc, page)?.set("Resources", Object::Dictionary(resources));
    Ok(())
}

fn page_dict(doc: &mut Document, page: ObjectId) -> Result<&mut Dictionary, String> {
    doc.get_object_mut(page)
        .and_then(Object::as_dict_mut)
        .map_err(|_| "Cannot edit a page".to_owned())
}

/// A resource name no existing entry of the page's `category` uses.
pub fn free_name(doc: &Document, page: ObjectId, category: &str, stem: &str) -> String {
    let taken = inherited(doc, page, b"Resources")
        .and_then(|r| r.as_dict().ok())
        .and_then(|r| r.get(category.as_bytes()).ok())
        .and_then(|v| doc.dereference(v).ok())
        .and_then(|(_, v)| v.as_dict().ok());
    (0..)
        .map(|n| format!("{stem}{n}"))
        .find(|name| !taken.is_some_and(|d| d.has(name.as_bytes())))
        .unwrap_or_else(|| stem.to_owned())
}

/// Draw `ops` (in visual coordinates) over or under the page.
pub fn attach(
    doc: &mut Document,
    page: ObjectId,
    ops: &str,
    under: bool,
    resources: &Resources,
) -> Result<(), String> {
    let [a, b, c, d, e, f] = frame(doc, page).matrix();
    let stamp = format!("q\n{a} {b} {c} {d} {e} {f} cm\n{ops}Q\n");
    let (opening, closing) = balance(doc, page);
    let existing = contents(doc, page);
    let mut stream = |text: String| {
        let mut stream = Stream::new(Dictionary::new(), text.into_bytes());
        let _ = stream.compress();
        Object::Reference(doc.add_object(stream))
    };
    let stamp = stream(stamp);
    let open = stream("q\n".repeat(opening));
    let close = stream(format!("\n{}", "Q\n".repeat(closing)));
    let mut list = Vec::with_capacity(existing.len() + 3);
    if under {
        list.push(stamp.clone());
    }
    list.push(open);
    list.extend(existing);
    list.push(close);
    if !under {
        list.push(stamp);
    }
    add_resources(doc, page, resources)?;
    let dict = page_dict(doc, page)?;
    dict.set("Contents", Object::Array(list));
    // Drawn markup is now ordinary page content.
    dict.remove(b"OmniMarkup");
    Ok(())
}
