//! Local recovery of damaged PDFs (#588). The object table is never trusted:
//! every `N G obj` in the file is read back into a fresh document with new
//! cross-references, and the pages that survive are gathered under one page
//! tree. Bytes in, bytes out; nothing here touches a file.

use std::collections::{BTreeMap, HashSet};
use std::io::Write;

use lopdf::{Dictionary, Document, Object, ObjectId, ObjectStream};
use memchr::memmem;

pub const ENCRYPTED: &str = "Encrypted PDF · unlock it with its password instead of repairing it";
pub const UNRECOVERABLE: &str = "No readable pages could be recovered from this file";

#[derive(Debug, PartialEq, Eq)]
pub enum RepairError {
    /// Encrypted: no other recovery stage may try either.
    Encrypted,
    Unrecoverable,
}

impl std::fmt::Display for RepairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Encrypted => ENCRYPTED,
            Self::Unrecoverable => UNRECOVERABLE,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repaired {
    pub bytes: Vec<u8>,
    pub pages: usize,
    /// How many pages the damaged file claimed or showed signs of.
    pub expected: usize,
    /// Some object or page content could not be read.
    pub lost: bool,
}

/// What to tell the user about a recovered copy.
pub fn summary(pages: usize, expected: usize, lost: bool) -> String {
    let noun = |n| if n == 1 { "page" } else { "pages" };
    if pages < expected {
        format!(
            "Recovered {pages} of {expected} {} · some content may have been omitted",
            noun(expected)
        )
    } else if lost {
        format!(
            "Recovered {pages} {} · some content may have been omitted",
            noun(pages)
        )
    } else {
        format!("Recovered {pages} {}", noun(pages))
    }
}

struct RawObject<'a> {
    generation: u16,
    body: &'a [u8],
    /// Stream data, when the object is a stream.
    data: Option<&'a [u8]>,
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | 0 | 12)
}

/// The `N G` in front of an `obj` keyword at `at`.
fn header(bytes: &[u8], at: usize) -> Option<(u32, u16, usize)> {
    let mut end = at;
    let mut number = |end: &mut usize| {
        let mut i = *end;
        while i > 0 && is_space(bytes[i - 1]) {
            i -= 1;
        }
        if i == *end {
            return None;
        }
        let last = i;
        while i > 0 && bytes[i - 1].is_ascii_digit() {
            i -= 1;
        }
        *end = i;
        std::str::from_utf8(&bytes[i..last])
            .ok()?
            .parse::<u32>()
            .ok()
    };
    let generation = number(&mut end)?;
    let id = number(&mut end)?;
    Some((id, u16::try_from(generation).ok()?, end))
}

/// Every object in file order, so a later revision replaces an earlier one.
fn scan(bytes: &[u8]) -> (BTreeMap<u32, RawObject<'_>>, usize) {
    let mut objects = BTreeMap::new();
    let mut unreadable = 0;
    let starts: Vec<(usize, u32, u16, usize)> = memmem::find_iter(bytes, b"obj")
        .filter_map(|at| {
            if bytes.get(at + 3).is_some_and(u8::is_ascii_alphanumeric) {
                return None;
            }
            let (id, generation, begin) = header(bytes, at)?;
            (id > 0).then_some((at + 3, id, generation, begin))
        })
        .collect();
    let mut consumed = 0;
    for (index, &(body_start, id, generation, begin)) in starts.iter().enumerate() {
        // A marker inside an earlier stream is data, not an object.
        if begin < consumed {
            continue;
        }
        let limit = starts.get(index + 1).map_or(bytes.len(), |next| next.3);
        let head = &bytes[body_start..limit];
        let end = memmem::find(head, b"endobj");
        let stream = memmem::find(head, b"stream").filter(|&s| end.is_none_or(|e| s < e));
        let object = match stream {
            Some(keyword) => {
                let dict = &head[..keyword];
                let mut from = body_start + keyword + b"stream".len();
                from += usize::from(bytes.get(from) == Some(&b'\r'));
                from += usize::from(bytes.get(from) == Some(&b'\n'));
                // Stream data may itself contain `N 0 obj`, so look past it.
                let Some(length) = memmem::find(&bytes[from..], b"endstream") else {
                    unreadable += 1;
                    continue;
                };
                let mut to = from + length;
                consumed = to;
                to -= usize::from(to > from && bytes[to - 1] == b'\n');
                to -= usize::from(to > from && bytes[to - 1] == b'\r');
                RawObject {
                    generation,
                    body: dict,
                    data: Some(&bytes[from..to]),
                }
            }
            None => {
                let Some(end) = end else {
                    unreadable += 1;
                    continue;
                };
                RawObject {
                    generation,
                    body: &head[..end],
                    data: None,
                }
            }
        };
        objects.insert(id, object);
    }
    (objects, unreadable)
}

/// `dict` with `/Length` set to the data actually found.
fn with_length(dict: &[u8], length: usize) -> Vec<u8> {
    let found = memmem::find_iter(dict, b"/Length")
        .find(|&at| dict.get(at + 7).is_none_or(|b| !b.is_ascii_alphanumeric()));
    let Some(at) = found else {
        let Some(close) = memmem::rfind(dict, b">>") else {
            return dict.to_vec();
        };
        let mut out = dict[..close].to_vec();
        let _ = write!(out, " /Length {length}");
        out.extend_from_slice(&dict[close..]);
        return out;
    };
    // Skip the old value: a number, or an `N G R` reference.
    let mut end = at + 7;
    let skip = |end: &mut usize, keep: fn(u8) -> bool| {
        while dict.get(*end).is_some_and(|&b| keep(b)) {
            *end += 1;
        }
    };
    skip(&mut end, is_space);
    skip(&mut end, |b| b.is_ascii_digit());
    let mut reference = end;
    skip(&mut reference, is_space);
    skip(&mut reference, |b| b.is_ascii_digit());
    skip(&mut reference, is_space);
    if dict.get(reference) == Some(&b'R') {
        end = reference + 1;
    }
    let mut out = dict[..at].to_vec();
    let _ = write!(out, "/Length {length}");
    out.extend_from_slice(&dict[end..]);
    out
}

/// The scanned objects written out again with a correct cross-reference table.
fn reassemble(objects: &BTreeMap<u32, RawObject>, root: Option<u32>, info: Option<u32>) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = BTreeMap::new();
    for (&id, object) in objects {
        offsets.insert(id, (out.len(), object.generation));
        let _ = writeln!(out, "{id} {} obj", object.generation);
        match object.data {
            Some(data) => {
                out.extend_from_slice(&with_length(object.body, data.len()));
                out.extend_from_slice(b"\nstream\n");
                out.extend_from_slice(data);
                out.extend_from_slice(b"\nendstream");
            }
            None => out.extend_from_slice(object.body),
        }
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let size = offsets.keys().next_back().map_or(1, |last| last + 1);
    out.extend_from_slice(b"xref\n0 1\n0000000000 65535 f \n");
    for (id, (offset, generation)) in &offsets {
        let _ = write!(out, "{id} 1\n{offset:010} {generation:05} n \n");
    }
    let _ = write!(out, "trailer\n<< /Size {size}");
    for (key, id) in [("Root", root), ("Info", info)] {
        if let Some(id) = id {
            let generation = objects.get(&id).map_or(0, |o| o.generation);
            let _ = write!(out, " /{key} {id} {generation} R");
        }
    }
    let _ = write!(out, " >>\nstartxref\n{xref}\n%%EOF\n");
    out
}

/// Whether any trailer or cross-reference stream names an `/Encrypt`
/// dictionary.
fn encrypted(bytes: &[u8], objects: &BTreeMap<u32, RawObject>) -> bool {
    let named = |part: &[u8]| {
        memmem::find_iter(part, b"/Encrypt")
            .any(|at| part.get(at + 8).is_none_or(|b| !b.is_ascii_alphabetic()))
    };
    security_dictionary(bytes)
        || memmem::find_iter(bytes, b"trailer").any(|at| {
            let tail = &bytes[at..];
            named(&tail[..memmem::find(tail, b"startxref").unwrap_or(tail.len().min(2048))])
        })
        || objects
            .values()
            .any(|o| memmem::find(o.body, b"/XRef").is_some() && named(o.body))
}

/// A standard security dictionary anywhere in the file, so a file cut off
/// before its trailer is still known to be encrypted.
fn security_dictionary(bytes: &[u8]) -> bool {
    memmem::find_iter(bytes, b"/Standard").any(|at| {
        let before = bytes[..at].trim_ascii_end();
        if !before.ends_with(b"/Filter") {
            return false;
        }
        let from = memmem::rfind(before, b" obj").unwrap_or(0);
        let rest = &bytes[from..];
        let object = &rest[..memmem::find(rest, b"endobj").unwrap_or(rest.len())];
        let has = |key: &[u8]| {
            memmem::find_iter(object, key).any(|at| {
                object
                    .get(at + key.len())
                    .is_some_and(|b| !b.is_ascii_alphanumeric())
            })
        };
        has(b"/O") && has(b"/U")
    })
}

/// The last `/Key N G R` in the file, from trailers and xref streams.
fn last_reference(bytes: &[u8], key: &[u8]) -> Option<u32> {
    memmem::rfind_iter(bytes, key).find_map(|at| {
        let tail = &bytes[at + key.len()..];
        let text = String::from_utf8_lossy(&tail[..tail.len().min(32)]);
        let mut words = text.split_ascii_whitespace();
        let id = words.next()?.parse().ok()?;
        words.next()?.parse::<u16>().ok()?;
        words.next()?.starts_with('R').then_some(id)
    })
}

/// Add the objects packed inside `/ObjStm` streams that are not already
/// present as plain ones.
fn expand_object_streams(doc: &mut Document) {
    let streams: Vec<ObjectId> = doc
        .objects
        .iter()
        .filter(|(_, o)| o.type_name().is_ok_and(|name| name == b"ObjStm"))
        .map(|(id, _)| *id)
        .collect();
    for id in streams {
        let Some(Object::Stream(stream)) = doc.objects.get(&id) else {
            continue;
        };
        let mut stream = stream.clone();
        let Ok(packed) = ObjectStream::new(&mut stream) else {
            continue;
        };
        for (id, object) in packed.objects {
            doc.objects.entry(id).or_insert(object);
        }
    }
}

fn is_typed(object: &Object, name: &[u8]) -> bool {
    object.as_dict().is_ok_and(|dict| dict.has_type(name))
}

/// Pages in tree order; `broken` is set when a branch could not be followed.
fn walk(
    doc: &Document,
    node: ObjectId,
    seen: &mut HashSet<ObjectId>,
    pages: &mut Vec<ObjectId>,
    broken: &mut bool,
) {
    if !seen.insert(node) {
        return;
    }
    let Ok(dict) = doc.get_dictionary(node) else {
        *broken = true;
        return;
    };
    let kids = dict
        .get(b"Kids")
        .ok()
        .and_then(|k| doc.dereference(k).ok())
        .and_then(|(_, k)| k.as_array().ok());
    match kids {
        Some(kids) => {
            for kid in kids {
                match kid.as_reference() {
                    Ok(kid) => walk(doc, kid, seen, pages, broken),
                    Err(_) => *broken = true,
                }
            }
        }
        None if dict.has_type(b"Page") => pages.push(node),
        None => *broken = true,
    }
}

const INHERITED: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

/// Copy attributes a page took from its ancestors onto the page itself.
fn inherit(doc: &Document, page: ObjectId) -> Option<Dictionary> {
    let mut dict = doc.get_dictionary(page).ok()?.clone();
    let mut parent = dict.get(b"Parent").and_then(Object::as_reference).ok();
    let mut seen = HashSet::new();
    while let Some(id) = parent.filter(|id| seen.insert(*id)) {
        let Ok(node) = doc.get_dictionary(id) else {
            break;
        };
        for key in INHERITED {
            if !dict.has(key)
                && let Ok(value) = node.get(key)
            {
                dict.set(key, value.clone());
            }
        }
        parent = node.get(b"Parent").and_then(Object::as_reference).ok();
    }
    if !dict.has(b"MediaBox") {
        dict.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
    }
    Some(dict)
}

/// Gather the surviving pages under one fresh page tree. Returns how many
/// pages the file claimed and whether content was lost.
fn rebuild_pages(doc: &mut Document) -> Result<(Vec<ObjectId>, usize, bool), RepairError> {
    let catalog = doc
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .ok()
        .filter(|id| doc.objects.get(id).is_some_and(|o| is_typed(o, b"Catalog")))
        .or_else(|| {
            doc.objects
                .iter()
                .rev()
                .find(|(_, o)| is_typed(o, b"Catalog"))
                .map(|(id, _)| *id)
        });
    let tree = catalog
        .and_then(|id| doc.get_dictionary(id).ok())
        .and_then(|c| c.get(b"Pages").and_then(Object::as_reference).ok());
    let declared = tree
        .and_then(|id| doc.get_dictionary(id).ok())
        .and_then(|d| d.get(b"Count").and_then(Object::as_i64).ok())
        .and_then(|c| usize::try_from(c).ok())
        .unwrap_or(0)
        .min(100_000);

    let mut pages = Vec::new();
    let mut broken = tree.is_none();
    if let Some(tree) = tree {
        walk(doc, tree, &mut HashSet::new(), &mut pages, &mut broken);
    }
    // Only a damaged tree adopts loose pages: in a sound one they are pages an
    // earlier save deleted.
    if broken || pages.len() < declared {
        let held: HashSet<ObjectId> = pages.iter().copied().collect();
        let loose: Vec<ObjectId> = doc
            .objects
            .iter()
            .filter(|(id, o)| !held.contains(id) && is_typed(o, b"Page"))
            .map(|(id, _)| *id)
            .collect();
        pages.extend(loose);
    }
    if pages.is_empty() {
        return Err(RepairError::Unrecoverable);
    }
    let expected = declared.max(pages.len());

    let mut lost = false;
    let flattened: Vec<(ObjectId, Dictionary)> = pages
        .iter()
        .filter_map(|&id| Some((id, inherit(doc, id)?)))
        .collect();
    let root = doc.new_object_id();
    for (id, mut page) in flattened {
        let present = |o: &Object| {
            o.as_reference()
                .is_ok_and(|id| doc.objects.contains_key(&id))
        };
        match page.get(b"Contents").cloned() {
            Ok(Object::Reference(content)) if !doc.objects.contains_key(&content) => {
                page.remove(b"Contents");
                lost = true;
            }
            Ok(Object::Array(parts)) => {
                let kept: Vec<Object> = parts.iter().filter(|o| present(o)).cloned().collect();
                lost |= kept.len() != parts.len();
                page.set("Contents", kept);
            }
            _ => {}
        }
        page.set("Parent", root);
        doc.objects.insert(id, Object::Dictionary(page));
    }
    let mut node = Dictionary::new();
    node.set("Type", Object::Name(b"Pages".to_vec()));
    node.set(
        "Kids",
        pages
            .iter()
            .map(|id| Object::Reference(*id))
            .collect::<Vec<_>>(),
    );
    node.set("Count", pages.len() as i64);
    doc.objects.insert(root, Object::Dictionary(node));

    match catalog {
        Some(id) => doc
            .get_dictionary_mut(id)
            .map_err(|_| RepairError::Unrecoverable)?
            .set("Pages", root),
        None => {
            let mut fresh = Dictionary::new();
            fresh.set("Type", Object::Name(b"Catalog".to_vec()));
            fresh.set("Pages", root);
            let id = doc.add_object(fresh);
            doc.trailer.set("Root", id);
        }
    }
    if let Some(id) = catalog {
        doc.trailer.set("Root", id);
    }
    Ok((pages, expected, lost))
}

/// `input` from its `%PDF-` header on.
fn from_header(input: &[u8]) -> &[u8] {
    memmem::find(input, b"%PDF-").map_or(input, |at| &input[at..])
}

/// How many pages the damaged file shows signs of, for recovery stages that
/// cannot tell what they missed.
pub fn page_evidence(input: &[u8]) -> usize {
    let (objects, _) = scan(from_header(input));
    objects
        .values()
        .filter(|o| {
            memmem::find_iter(o.body, b"/Page")
                .any(|at| o.body.get(at + 5).is_none_or(|b| !b.is_ascii_alphabetic()))
        })
        .count()
}

pub fn repair(input: &[u8]) -> Result<Repaired, RepairError> {
    let input = from_header(input);
    let (objects, unreadable) = scan(input);
    if encrypted(input, &objects) {
        return Err(RepairError::Encrypted);
    }
    if objects.is_empty() {
        return Err(RepairError::Unrecoverable);
    }
    let root = last_reference(input, b"/Root").filter(|id| objects.contains_key(id));
    let info = last_reference(input, b"/Info").filter(|id| objects.contains_key(id));
    let rebuilt = reassemble(&objects, root, info);
    let mut doc = Document::load_mem(&rebuilt).map_err(|_| RepairError::Unrecoverable)?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err(RepairError::Encrypted);
    }
    expand_object_streams(&mut doc);
    // Objects the scan found but the parser rejected.
    let parsed: HashSet<u32> = doc.objects.keys().map(|id| id.0).collect();
    let rejected = objects
        .iter()
        .filter(|(id, o)| {
            // Object and cross-reference streams are consumed on load.
            !parsed.contains(id)
                && memmem::find(o.body, b"/ObjStm").is_none()
                && memmem::find(o.body, b"/XRef").is_none()
        })
        .count();
    doc.max_id = doc.objects.keys().map(|id| id.0).max().unwrap_or(0);
    let (pages, expected, missing) = rebuild_pages(&mut doc)?;

    doc.objects.retain(|_, object| {
        !object
            .type_name()
            .is_ok_and(|name| matches!(name, b"ObjStm" | b"XRef"))
    });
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
        doc.trailer.remove(key.as_bytes());
    }
    doc.prune_objects();
    doc.renumber_objects();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)
        .map_err(|_| RepairError::Unrecoverable)?;
    let reopened = Document::load_mem(&bytes).map_err(|_| RepairError::Unrecoverable)?;
    if reopened.get_pages().len() != pages.len() {
        return Err(RepairError::Unrecoverable);
    }
    Ok(Repaired {
        bytes,
        pages: pages.len(),
        expected,
        lost: missing || unreadable + rejected > 0,
    })
}

#[cfg(test)]
mod tests;
