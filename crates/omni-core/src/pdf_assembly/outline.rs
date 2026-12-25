//! Reading, retargeting and writing `/Outlines`.

use std::collections::{HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId, decode_text_string, text_string};

const MAX_DEPTH: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    pub title: String,
    /// Zero-based target page.
    pub page: Option<usize>,
    pub children: Vec<Bookmark>,
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    doc.dereference(object).ok().map(|(_, object)| object)
}

fn entry<'a>(doc: &'a Document, dictionary: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    resolve(doc, dictionary.get(key).ok()?)
}

/// The explicit destination array a name or string stands for.
pub(super) fn named(doc: &Document, value: &Object) -> Option<Object> {
    let name = match resolve(doc, value)? {
        Object::Name(name) => name.as_slice(),
        Object::String(name, _) => name.as_slice(),
        _ => return None,
    };
    let catalog = doc.catalog().ok()?;
    let found = entry(doc, catalog, b"Dests")
        .and_then(|d| d.as_dict().ok())
        .and_then(|d| entry(doc, d, name))
        .or_else(|| {
            let names = entry(doc, catalog, b"Names")?.as_dict().ok()?;
            let tree = entry(doc, names, b"Dests")?.as_dict().ok()?;
            search(doc, tree, name, 0)
        })?;
    match found {
        Object::Dictionary(d) => entry(doc, d, b"D").cloned(),
        other => Some(other.clone()),
    }
}

fn search<'a>(
    doc: &'a Document,
    node: &'a Dictionary,
    name: &[u8],
    depth: usize,
) -> Option<&'a Object> {
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(pairs) = entry(doc, node, b"Names").and_then(|n| n.as_array().ok()) {
        for pair in pairs.chunks_exact(2) {
            if resolve(doc, &pair[0]).is_some_and(|k| k.as_str().is_ok_and(|k| k == name)) {
                return resolve(doc, &pair[1]);
            }
        }
    }
    entry(doc, node, b"Kids")?
        .as_array()
        .ok()?
        .iter()
        .filter_map(|kid| resolve(doc, kid)?.as_dict().ok())
        .find_map(|kid| search(doc, kid, name, depth + 1))
}

fn target(doc: &Document, item: &Dictionary) -> Option<ObjectId> {
    let dest = item
        .get(b"Dest")
        .ok()
        .or_else(|| entry(doc, item, b"A")?.as_dict().ok()?.get(b"D").ok())?;
    let explicit = named(doc, dest);
    let array = match &explicit {
        Some(found) => found,
        None => resolve(doc, dest)?,
    };
    array.as_array().ok()?.first()?.as_reference().ok()
}

pub(super) fn read(doc: &Document, pages: &[ObjectId]) -> Vec<Bookmark> {
    let index: HashMap<ObjectId, usize> = pages.iter().copied().zip(0..).collect();
    let Some(root) = doc
        .catalog()
        .ok()
        .and_then(|c| entry(doc, c, b"Outlines"))
        .and_then(|o| o.as_dict().ok())
    else {
        return Vec::new();
    };
    // A shared visited set stops loops in damaged outlines.
    siblings(doc, &index, root, &mut HashSet::new(), 0)
}

fn siblings(
    doc: &Document,
    index: &HashMap<ObjectId, usize>,
    parent: &Dictionary,
    visited: &mut HashSet<ObjectId>,
    depth: usize,
) -> Vec<Bookmark> {
    let mut out = Vec::new();
    let mut next = parent.get(b"First").and_then(Object::as_reference).ok();
    while let Some(id) = next.filter(|&id| depth < MAX_DEPTH && visited.insert(id)) {
        let Ok(item) = doc.get_dictionary(id) else {
            break;
        };
        out.push(Bookmark {
            title: entry(doc, item, b"Title")
                .and_then(|t| decode_text_string(t).ok())
                .unwrap_or_default(),
            page: target(doc, item).and_then(|id| index.get(&id).copied()),
            children: siblings(doc, index, item, visited, depth + 1),
        });
        next = item.get(b"Next").and_then(Object::as_reference).ok();
    }
    out
}

/// Keep the entries whose page (or a child's) was copied, at its new place.
pub(super) fn retarget(entries: Vec<Bookmark>, moved: &HashMap<usize, usize>) -> Vec<Bookmark> {
    entries
        .into_iter()
        .filter_map(|bookmark| {
            let children = retarget(bookmark.children, moved);
            let page = bookmark
                .page
                .and_then(|p| moved.get(&p).copied())
                .or_else(|| children.first().and_then(|c| c.page))?;
            Some(Bookmark {
                title: bookmark.title,
                page: Some(page),
                children,
            })
        })
        .collect()
}

/// Add an outline tree to `doc`, returning its root.
pub(super) fn write(
    doc: &mut Document,
    pages: &[ObjectId],
    entries: &[Bookmark],
) -> Option<ObjectId> {
    if entries.is_empty() {
        return None;
    }
    let root = doc.new_object_id();
    let mut dictionary = Dictionary::new();
    dictionary.set("Type", Object::Name(b"Outlines".to_vec()));
    link(doc, pages, root, &mut dictionary, entries);
    doc.objects.insert(root, Object::Dictionary(dictionary));
    Some(root)
}

/// Create `entries` under `parent`. Children start collapsed.
fn link(
    doc: &mut Document,
    pages: &[ObjectId],
    parent_id: ObjectId,
    parent: &mut Dictionary,
    entries: &[Bookmark],
) {
    let ids: Vec<_> = entries.iter().map(|_| doc.new_object_id()).collect();
    for (at, bookmark) in entries.iter().enumerate() {
        let mut item = Dictionary::new();
        item.set("Title", text_string(&bookmark.title));
        item.set("Parent", parent_id);
        if let Some(&page) = bookmark.page.and_then(|p| pages.get(p)) {
            item.set(
                "Dest",
                vec![Object::Reference(page), Object::Name(b"Fit".to_vec())],
            );
        }
        if at > 0 {
            item.set("Prev", ids[at - 1]);
        }
        if let Some(&next) = ids.get(at + 1) {
            item.set("Next", next);
        }
        if !bookmark.children.is_empty() {
            link(doc, pages, ids[at], &mut item, &bookmark.children);
            item.set("Count", -(bookmark.children.len() as i64));
        }
        doc.objects.insert(ids[at], Object::Dictionary(item));
    }
    if let (Some(&first), Some(&last)) = (ids.first(), ids.last()) {
        parent.set("First", first);
        parent.set("Last", last);
        parent.set("Count", ids.len() as i64);
    }
}
