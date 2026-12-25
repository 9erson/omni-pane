//! Removes what hidden optional content ("layers") paints, so text and
//! picture extraction sees only what a viewer shows. PDFium's text API
//! ignores layer visibility.

use std::collections::HashSet;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::pdf_extract::load_unprotected;

const FAILED: &str = "Cannot separate this PDF's hidden layers";

/// `bytes` unchanged when no layer is hidden.
pub fn remove_hidden(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut doc = load_unprotected(bytes)?;
    let off = hidden_groups(&doc);
    if off.is_empty() {
        return Ok(bytes.to_vec());
    }
    let mut cleaner = Cleaner {
        off,
        forms: HashSet::new(),
    };
    for page in doc.get_pages().into_values().collect::<Vec<_>>() {
        let resources = inherited_resources(&doc, page);
        let content = doc.get_page_content(page);
        let content = cleaner.content(&mut doc, &content, &resources)?;
        let id = doc.add_object(Stream::new(dictionary! {}, content));
        doc.get_dictionary_mut(page)
            .map_err(|_| FAILED)?
            .set("Contents", id);
    }
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|_| FAILED)?;
    Ok(out)
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> &'a Object {
    doc.dereference(object).map_or(object, |(_, o)| o)
}

fn entry<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    dict.get(key).ok().map(|o| resolve(doc, o))
}

fn references(doc: &Document, dict: &Dictionary, key: &[u8]) -> Vec<ObjectId> {
    match dict.get(key) {
        Ok(one @ Object::Reference(id)) if resolve(doc, one).as_array().is_err() => vec![*id],
        Ok(list) => resolve(doc, list)
            .as_array()
            .map(|a| a.iter().filter_map(|o| o.as_reference().ok()).collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// The groups the default configuration switches off.
fn hidden_groups(doc: &Document) -> HashSet<ObjectId> {
    let Some(properties) = doc
        .catalog()
        .ok()
        .and_then(|c| entry(doc, c, b"OCProperties"))
        .and_then(|p| p.as_dict().ok())
    else {
        return HashSet::new();
    };
    let Some(config) = entry(doc, properties, b"D").and_then(|d| d.as_dict().ok()) else {
        return HashSet::new();
    };
    if config
        .get(b"BaseState")
        .and_then(Object::as_name)
        .is_ok_and(|s| s == b"OFF")
    {
        let on: HashSet<_> = references(doc, config, b"ON").into_iter().collect();
        references(doc, properties, b"OCGs")
            .into_iter()
            .filter(|g| !on.contains(g))
            .collect()
    } else {
        references(doc, config, b"OFF").into_iter().collect()
    }
}

fn inherited_resources(doc: &Document, page: ObjectId) -> Dictionary {
    let mut node = page;
    // Bounded against a cyclic page tree.
    for _ in 0..64 {
        let Ok(dict) = doc.get_dictionary(node) else {
            break;
        };
        if let Some(found) = entry(doc, dict, b"Resources").and_then(|r| r.as_dict().ok()) {
            return found.clone();
        }
        match dict.get(b"Parent").and_then(Object::as_reference) {
            Ok(parent) => node = parent,
            Err(_) => break,
        }
    }
    Dictionary::new()
}

struct Cleaner {
    off: HashSet<ObjectId>,
    /// Form XObjects already rewritten (or being rewritten).
    forms: HashSet<ObjectId>,
}

impl Cleaner {
    /// Whether an optional content group or membership dictionary is hidden.
    fn hidden(&self, doc: &Document, object: &Object) -> bool {
        if object.as_reference().is_ok_and(|id| self.off.contains(&id)) {
            return true;
        }
        let Ok(dict) = resolve(doc, object).as_dict() else {
            return false;
        };
        let groups = references(doc, dict, b"OCGs");
        if groups.is_empty() {
            return false;
        }
        let off = groups.iter().filter(|g| self.off.contains(g)).count();
        // A visibility expression is not evaluated: any hidden group hides.
        if dict.has(b"VE") {
            return off > 0;
        }
        match dict.get(b"P").and_then(Object::as_name).unwrap_or(b"AnyOn") {
            b"AllOn" => off > 0,
            b"AnyOff" => off == 0,
            b"AllOff" => off < groups.len(),
            _ => off == groups.len(),
        }
    }

    fn content(
        &mut self,
        doc: &mut Document,
        content: &[u8],
        resources: &Dictionary,
    ) -> Result<Vec<u8>, String> {
        let named = |doc: &Document, category: &[u8], name: &Object| -> Option<Object> {
            let name = name.as_name().ok()?;
            entry(doc, resources, category)?
                .as_dict()
                .ok()?
                .get(name)
                .ok()
                .cloned()
        };
        let mut kept = Vec::new();
        // One entry per open marked content section: whether it hides.
        let mut sections: Vec<bool> = Vec::new();
        for op in Content::decode(content).map_err(|_| FAILED)?.operations {
            let hidden = sections.contains(&true);
            match op.operator.as_str() {
                "BMC" => sections.push(false),
                "BDC" => {
                    let layer = op.operands.first().and_then(|o| o.as_name().ok())
                        == Some(b"OC".as_slice());
                    let group = op.operands.get(1).and_then(|p| match p {
                        Object::Name(_) => named(doc, b"Properties", p),
                        other => Some(other.clone()),
                    });
                    sections.push(layer && group.is_some_and(|g| self.hidden(doc, &g)));
                }
                "EMC" => {
                    sections.pop();
                }
                "Do" => {
                    let object = op.operands.first().and_then(|n| named(doc, b"XObject", n));
                    if let Some(id) = object.and_then(|o| o.as_reference().ok()) {
                        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
                            return Err(FAILED.into());
                        };
                        if hidden || stream.dict.get(b"OC").is_ok_and(|g| self.hidden(doc, g)) {
                            continue;
                        }
                        self.form(doc, id, resources)?;
                    }
                }
                // Painting is dropped; state and positioning operators stay.
                "Tj" | "TJ" | "sh" | "BI" if hidden => continue,
                "'" | "\"" if hidden => {
                    kept.push(Operation::new("T*", vec![]));
                    continue;
                }
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" if hidden => {
                    kept.push(Operation::new("n", vec![]));
                    continue;
                }
                _ => {}
            }
            kept.push(op);
        }
        Content { operations: kept }
            .encode()
            .map_err(|_| FAILED.into())
    }

    fn form(
        &mut self,
        doc: &mut Document,
        id: ObjectId,
        inherited: &Dictionary,
    ) -> Result<(), String> {
        if !self.forms.insert(id) {
            return Ok(());
        }
        let stream = doc
            .get_object(id)
            .and_then(Object::as_stream)
            .map_err(|_| FAILED)?
            .clone();
        if stream.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Form") {
            return Ok(());
        }
        let resources = entry(doc, &stream.dict, b"Resources")
            .and_then(|r| r.as_dict().ok())
            .unwrap_or(inherited)
            .clone();
        let content = if stream.dict.has(b"Filter") {
            stream.decompressed_content().map_err(|_| FAILED)?
        } else {
            stream.content.clone()
        };
        let content = self.content(doc, &content, &resources)?;
        let mut dict = stream.dict;
        dict.remove(b"Filter");
        dict.remove(b"DecodeParms");
        doc.objects.insert(id, Stream::new(dict, content).into());
        Ok(())
    }
}
