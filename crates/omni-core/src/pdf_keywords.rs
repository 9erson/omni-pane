//! PDF keywords: the Info dictionary's `/Keywords`, mirrored into the
//! catalog's XMP stream when the document has one.

use crate::xmp;
use lopdf::{Dictionary, Document, Object, decode_text_string, text_string};

const UNREADABLE: &str = "Cannot safely rewrite this PDF's keywords";

fn info(doc: &Document) -> Option<&Dictionary> {
    let entry = doc.trailer.get(b"Info").ok()?;
    doc.dereference(entry).ok()?.1.as_dict().ok()
}

fn metadata_stream(doc: &Document) -> Option<lopdf::ObjectId> {
    doc.catalog()
        .ok()?
        .get(b"Metadata")
        .and_then(Object::as_reference)
        .ok()
}

fn from_document(doc: &Document) -> Vec<String> {
    let mut found: Vec<String> = info(doc)
        .and_then(|info| info.get(b"Keywords").ok())
        .and_then(|value| doc.dereference(value).ok())
        .and_then(|(_, value)| decode_text_string(value).ok())
        .map(|text| {
            text.split([',', ';'])
                .map(|k| k.trim().to_owned())
                .collect()
        })
        .unwrap_or_default();
    if let Some(stream) = metadata_stream(doc)
        .and_then(|id| doc.get_object(id).ok())
        .and_then(|o| o.as_stream().ok())
    {
        let content = stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone());
        found.extend(xmp::keywords(&content));
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|k| !k.is_empty() && seen.insert(k.clone()));
    found
}

pub fn read_keywords(bytes: &[u8]) -> Vec<String> {
    match Document::load_mem(bytes) {
        Ok(doc) if !doc.is_encrypted() => from_document(&doc),
        _ => Vec::new(),
    }
}

/// `bytes` carrying exactly `keywords`, re-read before it is returned.
/// Encrypted documents are refused: rewriting would drop their protection.
pub fn write_keywords(bytes: &[u8], keywords: &[String]) -> Result<Vec<u8>, String> {
    let mut doc = Document::load_mem(bytes).map_err(|_| UNREADABLE)?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err("Protected PDF · keywords can't be changed".into());
    }
    let pages = doc.get_pages().len();
    if pages == 0 {
        return Err(UNREADABLE.into());
    }
    let mut dictionary = info(&doc).cloned().unwrap_or_default();
    if keywords.is_empty() {
        dictionary.remove(b"Keywords");
    } else {
        dictionary.set("Keywords", text_string(&keywords.join(", ")));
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
    if let Some(id) = metadata_stream(&doc) {
        let stream = doc
            .get_object_mut(id)
            .and_then(Object::as_stream_mut)
            .map_err(|_| UNREADABLE)?;
        let content = stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone());
        let packet = xmp::set_keywords(&content, keywords)?;
        stream.dict.remove(b"Filter");
        stream.dict.remove(b"DecodeParms");
        stream.set_content(packet);
    }
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|_| UNREADABLE)?;
    let reopened = Document::load_mem(&out).map_err(|_| UNREADABLE)?;
    let mut written = from_document(&reopened);
    let mut wanted = keywords.to_vec();
    written.sort();
    wanted.sort();
    if written != wanted || reopened.get_pages().len() != pages {
        return Err("Could not verify the written keywords · nothing was changed".into());
    }
    Ok(out)
}

/// A signature covers the file's exact bytes, so rewriting breaks it.
pub fn is_signed(bytes: &[u8]) -> bool {
    memchr::memmem::find(bytes, b"/ByteRange").is_some()
}
