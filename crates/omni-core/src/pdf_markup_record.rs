//! What keeps baked canvas markup editable after reopening (#443, #444).
//! Shapes and signatures are flattened into page content so every viewer
//! shows them; alongside, each such page carries a small `/OmniMarkup`
//! entry holding the model they were drawn from and how many page objects
//! they occupy. The entry counts only while the page content is exactly
//! what it was written for, so an edit by another program turns the shapes
//! into ordinary page content instead of being overwritten.

use crate::pdf_markup::CanvasShape;
use crate::pdf_signature::{SignatureContent, SignaturePlacement};
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};

const KEY: &[u8] = b"OmniMarkup";
const VERSION: u32 = 1;

/// One page's markup model, in rendered-page space.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageMarkup {
    pub shapes: Vec<CanvasShape>,
    pub signatures: Vec<(SignaturePlacement, SignatureContent)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    version: u32,
    /// Fingerprint of the page content the record describes.
    content: u64,
    /// The visible box `[l, b, r, t]` and quarter turns when written.
    frame: [f64; 4],
    quarters: u8,
    /// Page objects the markup occupies at the end of the content.
    objects: usize,
    #[serde(default)]
    shapes: Vec<CanvasShape>,
    #[serde(default)]
    signatures: Vec<(SignaturePlacement, SignatureContent)>,
}

const FAILED: &str = "Cannot record the markup";

/// Whether `bytes` can hold any record; spares parsing ordinary files.
pub fn may_hold_records(bytes: &[u8]) -> bool {
    bytes.windows(KEY.len()).any(|window| window == KEY)
}

pub(crate) fn inherited<'a>(
    document: &'a Document,
    page: ObjectId,
    key: &[u8],
) -> Option<&'a Object> {
    let mut node = document.get_dictionary(page).ok()?;
    for _ in 0..32 {
        if let Ok(value) = node.get(key) {
            return document.dereference(value).ok().map(|(_, value)| value);
        }
        let parent = node.get(b"Parent").ok()?.as_reference().ok()?;
        node = document.get_dictionary(parent).ok()?;
    }
    None
}

/// The page's visible box and quarter turns.
fn geometry(document: &Document, page: ObjectId) -> ([f64; 4], u8) {
    let boxed = |key: &[u8]| {
        let array = inherited(document, page, key)?.as_array().ok()?;
        let n: Vec<f64> = array
            .iter()
            .filter_map(|value| value.as_float().ok().map(f64::from))
            .collect();
        (n.len() == 4).then(|| {
            [
                n[0].min(n[2]),
                n[1].min(n[3]),
                n[0].max(n[2]),
                n[1].max(n[3]),
            ]
        })
    };
    let frame = boxed(b"CropBox")
        .or_else(|| boxed(b"MediaBox"))
        .unwrap_or([0., 0., 612., 792.]);
    let turn = inherited(document, page, b"Rotate")
        .and_then(|value| value.as_i64().ok())
        .unwrap_or(0);
    (frame, (turn.rem_euclid(360) / 90) as u8)
}

/// FNV-1a over the decoded page content and effective `/Resources`.
fn fingerprint(document: &Document, page: ObjectId) -> u64 {
    let mut hash = document
        .get_page_content(page)
        .iter()
        .filter(|byte| !byte.is_ascii_whitespace())
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, &byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    if let Some(resources) = inherited(document, page, b"Resources") {
        let mut visited = std::collections::HashMap::new();
        hash_object(document, resources, &mut hash, &mut visited, 0);
    }
    hash
}

fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash = (*hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
}

fn hash_object(
    document: &Document,
    object: &Object,
    hash: &mut u64,
    visited: &mut std::collections::HashMap<ObjectId, u32>,
    depth: u8,
) {
    if depth > 16 {
        hash_bytes(hash, b"D");
        return;
    }
    match object {
        Object::Null => hash_bytes(hash, b"N"),
        Object::Boolean(b) => hash_bytes(hash, if *b { b"T" } else { b"F" }),
        Object::Integer(i) => {
            hash_bytes(hash, b"I");
            hash_bytes(hash, &i.to_le_bytes());
        }
        Object::Real(r) => {
            hash_bytes(hash, b"R");
            hash_bytes(hash, &r.to_bits().to_le_bytes());
        }
        Object::Name(n) => {
            hash_bytes(hash, b"/");
            hash_bytes(hash, &(n.len() as u64).to_le_bytes());
            hash_bytes(hash, n);
        }
        Object::String(s, _) => {
            hash_bytes(hash, b"S");
            hash_bytes(hash, &(s.len() as u64).to_le_bytes());
            hash_bytes(hash, s);
        }
        Object::Array(items) => {
            hash_bytes(hash, b"[");
            hash_bytes(hash, &(items.len() as u64).to_le_bytes());
            for item in items {
                hash_object(document, item, hash, visited, depth + 1);
            }
            hash_bytes(hash, b"]");
        }
        Object::Dictionary(dict) => {
            hash_bytes(hash, b"{");
            let mut keys: Vec<&Vec<u8>> = dict.iter().map(|(k, _)| k).collect();
            keys.sort();
            hash_bytes(hash, &(keys.len() as u64).to_le_bytes());
            for key in keys {
                hash_bytes(hash, &(key.len() as u64).to_le_bytes());
                hash_bytes(hash, key);
                if let Ok(value) = dict.get(key) {
                    hash_object(document, value, hash, visited, depth + 1);
                }
            }
            hash_bytes(hash, b"}");
        }
        Object::Stream(stream) => {
            hash_bytes(hash, b"M");
            let dict_obj = Object::Dictionary(stream.dict.clone());
            hash_object(document, &dict_obj, hash, visited, depth + 1);
            hash_bytes(hash, &(stream.content.len() as u64).to_le_bytes());
            hash_bytes(hash, &stream.content);
        }
        Object::Reference(id) => {
            hash_bytes(hash, b"&");
            if let Some(&seen) = visited.get(id) {
                hash_bytes(hash, b"C");
                hash_bytes(hash, &seen.to_le_bytes());
            } else {
                let tag = visited.len() as u32;
                visited.insert(*id, tag);
                if let Ok(target) = document.get_object(*id) {
                    hash_object(document, target, hash, visited, depth + 1);
                }
            }
        }
    }
}

/// The page's record, when it still matches the page it sits on.
fn record(document: &Document, page: ObjectId) -> Option<Record> {
    let text = document
        .get_dictionary(page)
        .ok()?
        .get(KEY)
        .ok()?
        .as_str()
        .ok()?;
    let record: Record = serde_json::from_slice(text).ok()?;
    (record.version == VERSION && record.content == fingerprint(document, page)).then_some(record)
}

fn page_id(document: &Document, page: u32) -> Option<ObjectId> {
    document.get_pages().into_values().nth(page as usize)
}

/// The number of page objects the markup on `page` occupies, when a valid
/// record says.
pub fn tail_objects(bytes: &[u8], page: u32) -> Option<usize> {
    if !may_hold_records(bytes) {
        return None;
    }
    let document = Document::load_mem(bytes).ok()?;
    let id = page_id(&document, page)?;
    record(&document, id).map(|record| record.objects)
}

/// `bytes` with `page` describing `markup`, drawn as its last `objects`
/// page objects. No objects removes the entry.
pub fn write(
    bytes: &[u8],
    page: u32,
    markup: &PageMarkup,
    objects: usize,
) -> Result<Vec<u8>, String> {
    let fail = |_| FAILED.to_owned();
    let mut document = Document::load_mem(bytes).map_err(fail)?;
    let id = page_id(&document, page).ok_or(FAILED)?;
    let entry = if objects == 0 {
        None
    } else {
        let (frame, quarters) = geometry(&document, id);
        let record = Record {
            version: VERSION,
            content: fingerprint(&document, id),
            frame,
            quarters,
            objects,
            shapes: markup.shapes.clone(),
            signatures: markup.signatures.clone(),
        };
        Some(serde_json::to_vec(&record).map_err(|_| FAILED.to_owned())?)
    };
    let dictionary: &mut Dictionary = document.get_dictionary_mut(id).map_err(fail)?;
    match entry {
        Some(entry) => dictionary.set(KEY, Object::String(entry, StringFormat::Hexadecimal)),
        None => {
            dictionary.remove(KEY);
        }
    }
    let mut out = Vec::new();
    document.save_to(&mut out).map_err(|_| FAILED.to_owned())?;
    Ok(out)
}

/// Remove every record. Flattened and redacted outputs must not carry the
/// model, which could repeat removed words.
pub fn strip(document: &mut Document) {
    for id in document.get_pages().into_values().collect::<Vec<_>>() {
        if let Ok(dictionary) = document.get_dictionary_mut(id) {
            dictionary.remove(KEY);
        }
    }
}

/// [`strip`] over serialized bytes; untouched when there is nothing to do.
pub fn stripped(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if !may_hold_records(&bytes) {
        return Ok(bytes);
    }
    let mut document = Document::load_mem(&bytes).map_err(|_| FAILED.to_owned())?;
    strip(&mut document);
    let mut out = Vec::new();
    document.save_to(&mut out).map_err(|_| FAILED.to_owned())?;
    Ok(out)
}

/// Carry a normalized point from the frame a record was written in to the
/// page as it is now (cropped or rotated since).
fn carried(p: (f64, f64), from: ([f64; 4], u8), to: ([f64; 4], u8)) -> (f64, f64) {
    let turn = |(x, y): (f64, f64), quarters: u8| match quarters % 4 {
        1 => (1. - y, x),
        2 => (1. - x, 1. - y),
        3 => (y, 1. - x),
        _ => (x, y),
    };
    let (x, y) = turn(p, 4 - from.1 % 4);
    let [l, b, r, t] = from.0;
    let point = (l + x * (r - l), t - y * (t - b));
    let [l, b, r, t] = to.0;
    let at = (
        ((point.0 - l) / (r - l).max(1.)).clamp(0., 1.),
        ((t - point.1) / (t - b).max(1.)).clamp(0., 1.),
    );
    turn(at, to.1)
}

/// Every valid record as `(page, markup)`.
pub fn read(bytes: &[u8]) -> Vec<(u32, PageMarkup)> {
    if !may_hold_records(bytes) {
        return Vec::new();
    }
    let Ok(document) = Document::load_mem(bytes) else {
        return Vec::new();
    };
    document
        .get_pages()
        .into_values()
        .enumerate()
        .filter_map(|(page, id)| {
            let record = record(&document, id)?;
            let from = (record.frame, record.quarters);
            let to = geometry(&document, id);
            let mut markup = PageMarkup {
                shapes: record.shapes,
                signatures: record.signatures,
            };
            if from != to {
                for shape in &mut markup.shapes {
                    *shape = shape.mapped(|p| carried(p, from, to));
                }
                for (placement, _) in &mut markup.signatures {
                    let (x, y, w, h) = placement.rect;
                    let a = carried((x, y), from, to);
                    let b = carried((x + w, y + h), from, to);
                    placement.rect = (
                        a.0.min(b.0),
                        a.1.min(b.1),
                        (a.0 - b.0).abs(),
                        (a.1 - b.1).abs(),
                    );
                }
            }
            (!markup.shapes.is_empty() || !markup.signatures.is_empty())
                .then_some((page as u32, markup))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_markup::{DEFAULT_COLOR, ShapeDraft, ShapeKind};
    use lopdf::{Stream, dictionary};

    fn one_page() -> Vec<u8> {
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let content = document.add_object(Stream::new(dictionary! {}, b"0 0 m 9 9 l S".to_vec()));
        let page = document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 400.into()],
        });
        document.objects.insert(
            pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into(),
        );
        let root = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", root);
        let mut out = Vec::new();
        document.save_to(&mut out).expect("save");
        out
    }

    fn edited(bytes: &[u8], change: impl FnOnce(&mut Document, ObjectId)) -> Vec<u8> {
        let mut document = Document::load_mem(bytes).expect("load");
        let id = page_id(&document, 0).expect("page");
        change(&mut document, id);
        let mut out = Vec::new();
        document.save_to(&mut out).expect("save");
        out
    }

    fn markup() -> PageMarkup {
        let mut draft = ShapeDraft::begin(ShapeKind::Text);
        draft.press((0.1, 0.2));
        draft.drag((0.5, 0.4));
        let mut shape = draft.shape(DEFAULT_COLOR).expect("shape");
        shape.text = "Héllo".to_owned();
        PageMarkup {
            shapes: vec![shape],
            signatures: Vec::new(),
        }
    }

    #[test]
    fn a_record_round_trips_until_the_page_content_changes() {
        let bytes = write(&one_page(), 0, &markup(), 2).expect("write");
        assert_eq!(read(&bytes), [(0, markup())]);
        assert_eq!(tail_objects(&bytes, 0), Some(2));

        let other = edited(&bytes, |document, id| {
            document
                .change_page_content(id, b"1 1 m S".to_vec())
                .expect("content");
        });
        assert!(read(&other).is_empty());
        assert_eq!(tail_objects(&other, 0), None);

        let cleared = write(&bytes, 0, &markup(), 0).expect("clear");
        assert!(!may_hold_records(&cleared));
        assert!(!may_hold_records(&stripped(bytes).expect("strip")));
    }

    #[test]
    fn a_crop_after_writing_keeps_shapes_on_their_content() {
        let bytes = write(&one_page(), 0, &markup(), 1).expect("write");
        let cropped = edited(&bytes, |document, id| {
            document.get_dictionary_mut(id).expect("page").set(
                "CropBox",
                vec![0.into(), 200.into(), 200.into(), 400.into()],
            );
        });
        let (_, carried) = read(&cropped).remove(0);
        let (x, y, w, h) = carried.shapes[0].bounds();
        assert!((x - 0.1).abs() < 1e-6 && (y - 0.4).abs() < 1e-6, "{x} {y}");
        assert!((w - 0.4).abs() < 1e-6 && (h - 0.4).abs() < 1e-6, "{w} {h}");
    }

    #[test]
    fn changing_resources_invalidates_the_record() {
        let base = edited(&one_page(), |document, id| {
            let font = document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });
            document.get_dictionary_mut(id).expect("page").set(
                "Resources",
                dictionary! { "Font" => dictionary! { "F1" => font } },
            );
        });
        let bytes = write(&base, 0, &markup(), 2).expect("write");
        assert_eq!(tail_objects(&bytes, 0), Some(2));
        assert_eq!(read(&bytes), [(0, markup())]);

        let changed = edited(&bytes, |document, id| {
            let font = document.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Courier",
            });
            document.get_dictionary_mut(id).expect("page").set(
                "Resources",
                dictionary! { "Font" => dictionary! { "F1" => font } },
            );
        });
        assert!(read(&changed).is_empty());
        assert_eq!(tail_objects(&changed, 0), None);
    }
}
