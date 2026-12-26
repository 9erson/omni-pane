//! PDF document properties and outlines (#585): edit `/Info` and the XMP
//! `/Metadata` packet together, strip both into a fresh single-revision file,
//! and add personal bookmarks to `/Outlines`. Every function rewrites the
//! whole document from bytes and never touches a file.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::Path;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, decode_text_string, text_string};

use crate::metadata_io::{EditField, FieldEdit, MetadataPatch};
use crate::xmp::{self, DocumentProperties};

/// The editable fields, in the order the sheet shows them.
pub const FIELDS: [EditField; 6] = [
    EditField::Title,
    EditField::Author,
    EditField::Subject,
    EditField::Keywords,
    EditField::Creator,
    EditField::Producer,
];

const MAX_BYTES: u64 = 128 * 1024 * 1024;
const UNREADABLE: &str = "Cannot safely rewrite this PDF";
const PROTECTED: &str = "Protected PDF · its metadata and outline can't be changed";

/// Remove what a cross-reference stream left in the trailer: it would point
/// into the old file.
pub(crate) fn drop_xref_stream_keys(trailer: &mut lopdf::Dictionary) {
    for key in [
        "Prev",
        "XRefStm",
        "Type",
        "W",
        "Index",
        "Length",
        "Filter",
        "DecodeParms",
    ] {
        trailer.remove(key.as_bytes());
    }
}

/// The whole file, within the size these rewrites accept.
pub fn load_file(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Unable to read the PDF: {e}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("PDF exceeds the 128 MiB metadata limit".into());
    }
    Ok(bytes)
}

fn load(bytes: &[u8]) -> Result<Document, String> {
    let doc = Document::load_mem(bytes).map_err(|_| UNREADABLE)?;
    if doc.is_encrypted() || doc.was_encrypted() || doc.encryption_state.is_some() {
        return Err(PROTECTED.into());
    }
    if doc.get_pages().is_empty() {
        return Err(UNREADABLE.into());
    }
    Ok(doc)
}

/// Serialize, and prove the result reopens with every page.
fn save(mut doc: Document) -> Result<Vec<u8>, String> {
    let pages = doc.get_pages().len();
    drop_xref_stream_keys(&mut doc.trailer);
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|_| UNREADABLE)?;
    let reopened = Document::load_mem(&out).map_err(|_| UNREADABLE)?;
    if reopened.get_pages().len() != pages {
        return Err("Could not verify the rewritten PDF · nothing was changed".into());
    }
    Ok(out)
}

fn info(doc: &Document) -> Option<&Dictionary> {
    let entry = doc.trailer.get(b"Info").ok()?;
    doc.dereference(entry).ok()?.1.as_dict().ok()
}

fn metadata_id(doc: &Document) -> Option<ObjectId> {
    doc.catalog()
        .ok()?
        .get(b"Metadata")
        .and_then(Object::as_reference)
        .ok()
}

fn packet(doc: &Document) -> Option<Vec<u8>> {
    let stream = doc.get_object(metadata_id(doc)?).ok()?.as_stream().ok()?;
    Some(
        stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone()),
    )
}

fn key(field: EditField) -> &'static str {
    match field {
        EditField::Title => "Title",
        EditField::Author => "Author",
        EditField::Subject => "Subject",
        EditField::Keywords => "Keywords",
        EditField::Creator => "Creator",
        _ => "Producer",
    }
}

/// `/Info` wins; XMP fills what it lacks.
fn current(doc: &Document) -> BTreeMap<EditField, String> {
    let held = packet(doc)
        .map(|p| xmp::document_properties(&p))
        .unwrap_or_default();
    let info = info(doc);
    FIELDS
        .into_iter()
        .filter_map(|field| {
            let value = info
                .and_then(|info| info.get(key(field).as_bytes()).ok())
                .and_then(|value| doc.dereference(value).ok())
                .and_then(|(_, value)| decode_text_string(value).ok())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| match field {
                    EditField::Title => held.title.clone(),
                    EditField::Author => held.author.clone(),
                    EditField::Subject => held.subject.clone(),
                    EditField::Keywords => held.keywords.join(", "),
                    EditField::Creator => held.creator.clone(),
                    _ => held.producer.clone(),
                });
            (!value.is_empty()).then_some((field, value))
        })
        .collect()
}

pub fn read(bytes: &[u8]) -> Result<BTreeMap<EditField, String>, String> {
    Ok(current(&load(bytes)?))
}

/// The patched document, its `/Info` and XMP packet saying the same thing.
/// A strip in the patch runs first.
pub fn edit(bytes: &[u8], patch: &MetadataPatch) -> Result<Vec<u8>, String> {
    let stripped;
    let bytes = if patch.strip.is_some() {
        stripped = strip(bytes)?;
        if patch.fields.is_empty() {
            return Ok(stripped);
        }
        &stripped[..]
    } else {
        bytes
    };
    let mut doc = load(bytes)?;
    let mut values = current(&doc);
    for (field, change) in &patch.fields {
        match change {
            FieldEdit::Set(text) => values.insert(*field, text.clone()),
            FieldEdit::Clear => values.remove(field),
        };
    }

    let mut dictionary = info(&doc).cloned().unwrap_or_default();
    for field in FIELDS {
        match values.get(&field) {
            Some(value) => dictionary.set(key(field), text_string(value)),
            None => {
                dictionary.remove(key(field).as_bytes());
            }
        }
    }
    match doc.trailer.get(b"Info").and_then(Object::as_reference) {
        Ok(id) => {
            doc.objects.insert(id, Object::Dictionary(dictionary));
        }
        Err(_) => {
            let id = doc.add_object(dictionary);
            doc.trailer.set("Info", id);
        }
    }

    let value = |field| values.get(&field).cloned().unwrap_or_default();
    let properties = DocumentProperties {
        title: value(EditField::Title),
        author: value(EditField::Author),
        subject: value(EditField::Subject),
        keywords: value(EditField::Keywords)
            .split([',', ';'])
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty())
            .collect(),
        creator: value(EditField::Creator),
        producer: value(EditField::Producer),
    };
    let old = packet(&doc).unwrap_or_else(|| xmp::EMPTY_PACKET.as_bytes().to_vec());
    let new = xmp::set_document_properties(&old, &properties)?;
    let mut header = Dictionary::new();
    header.set("Type", Object::Name(b"Metadata".to_vec()));
    header.set("Subtype", Object::Name(b"XML".to_vec()));
    let stream = Object::Stream(Stream::new(header, new).with_compression(false));
    match metadata_id(&doc) {
        Some(id) => {
            doc.objects.insert(id, stream);
        }
        None => {
            let id = doc.add_object(stream);
            doc.catalog_mut()
                .map_err(|_| UNREADABLE)?
                .set("Metadata", id);
        }
    }

    let out = save(doc)?;
    if read(&out)? != values {
        return Err("Could not verify the written metadata · nothing was changed".into());
    }
    Ok(out)
}

/// Drop what identifies an author or tool from one object, however deep.
fn scrub(object: &mut Object) {
    match object {
        Object::Array(items) => items.iter_mut().for_each(scrub),
        Object::Dictionary(dictionary) => scrub_dictionary(dictionary),
        Object::Stream(stream) => scrub_dictionary(&mut stream.dict),
        _ => {}
    }
}

fn scrub_dictionary(dictionary: &mut Dictionary) {
    for key in [&b"Metadata"[..], b"PieceInfo", b"LastModified"] {
        dictionary.remove(key);
    }
    // A markup annotation's /T is its author; a form widget's is its name.
    let markup = dictionary.has(b"Rect")
        && dictionary
            .get(b"Subtype")
            .and_then(Object::as_name)
            .is_ok_and(|subtype| subtype != b"Widget");
    if markup {
        dictionary.remove(b"T");
    }
    dictionary.iter_mut().for_each(|(_, value)| scrub(value));
}

/// A single-revision copy with no `/Info`, XMP, piece info, document ID or
/// annotation author, and nothing left over from earlier saves.
pub fn strip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut doc = load(bytes)?;
    doc.trailer.remove(b"Info");
    doc.trailer.remove(b"ID");
    doc.objects.retain(|_, object| {
        !object
            .type_name()
            .is_ok_and(|name| matches!(name, b"Metadata" | b"ObjStm" | b"XRef"))
    });
    doc.objects.values_mut().for_each(scrub);
    doc.prune_objects();
    doc.renumber_objects();
    save(doc)
}

/// The page an outline item opens, whether by `/Dest` or a go-to action.
fn destination(doc: &Document, item: &Dictionary) -> Option<ObjectId> {
    let dest = item.get(b"Dest").ok().or_else(|| {
        let action = doc.dereference(item.get(b"A").ok()?).ok()?.1;
        action.as_dict().ok()?.get(b"D").ok()
    })?;
    let array = doc.dereference(dest).ok()?.1.as_array().ok()?;
    array.first()?.as_reference().ok()
}

/// Append `bookmarks` (zero-based page, title) to the end of the outline,
/// keeping what is there. Entries already present are not repeated. Returns
/// the document and how many were added.
pub fn write_outlines(
    bytes: &[u8],
    bookmarks: &[(u32, String)],
) -> Result<(Vec<u8>, usize), String> {
    let mut doc = load(bytes)?;
    let pages = doc.get_pages();
    let root_entry = doc.catalog().map_err(|_| UNREADABLE)?.get(b"Outlines").ok();
    let root = match root_entry.cloned() {
        Some(Object::Reference(id)) if doc.get_dictionary(id).is_ok() => id,
        Some(Object::Dictionary(inline)) => doc.add_object(inline),
        _ => {
            let mut fresh = Dictionary::new();
            fresh.set("Type", Object::Name(b"Outlines".to_vec()));
            doc.add_object(fresh)
        }
    };
    doc.catalog_mut()
        .map_err(|_| UNREADABLE)?
        .set("Outlines", root);

    let link = |dictionary: &Dictionary, key: &[u8]| {
        dictionary.get(key).and_then(Object::as_reference).ok()
    };
    let mut present = HashSet::new();
    let mut last = None;
    let mut visited = HashSet::new();
    let mut next = link(doc.get_dictionary(root).map_err(|_| UNREADABLE)?, b"First");
    while let Some(id) = next {
        if !visited.insert(id) {
            return Err("This PDF's outline loops on itself".into());
        }
        let item = doc.get_dictionary(id).map_err(|_| UNREADABLE)?;
        let title = item
            .get(b"Title")
            .ok()
            .and_then(|t| doc.dereference(t).ok())
            .and_then(|(_, t)| decode_text_string(t).ok());
        if let (Some(title), Some(page)) = (title, destination(&doc, item)) {
            present.insert((page, title));
        }
        last = Some(id);
        next = link(item, b"Next");
    }

    let mut ordered = bookmarks.to_vec();
    ordered.sort_by_key(|(page, _)| *page);
    let mut added = 0;
    for (page, title) in ordered {
        let target = *pages
            .get(&(page + 1))
            .ok_or("A bookmark points past the last page")?;
        if !present.insert((target, title.clone())) {
            continue;
        }
        let mut item = Dictionary::new();
        item.set("Title", text_string(&title));
        item.set("Parent", root);
        item.set(
            "Dest",
            vec![Object::Reference(target), Object::Name(b"Fit".to_vec())],
        );
        if let Some(previous) = last {
            item.set("Prev", previous);
        }
        let id = doc.add_object(item);
        let (owner, key) = match last {
            Some(previous) => (previous, "Next"),
            None => (root, "First"),
        };
        doc.get_dictionary_mut(owner)
            .map_err(|_| UNREADABLE)?
            .set(key, id);
        doc.get_dictionary_mut(root)
            .map_err(|_| UNREADABLE)?
            .set("Last", id);
        last = Some(id);
        added += 1;
    }
    let outline = doc.get_dictionary_mut(root).map_err(|_| UNREADABLE)?;
    let count = outline.get(b"Count").and_then(Object::as_i64).unwrap_or(0);
    outline.set("Count", count.max(0) + added as i64);
    Ok((save(doc)?, added))
}

#[cfg(test)]
mod tests;
