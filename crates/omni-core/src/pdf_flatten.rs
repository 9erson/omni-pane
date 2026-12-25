//! Byte-level halves of Flatten PDF Copy (#590). PDFium's
//! `FPDFPage_Flatten` does the baking; it is only reachable in its print
//! mode through the safe bindings, so the chosen mode is expressed in the
//! annotation flags first. Afterwards nothing interactive may remain.

use crate::pdf_markup_record;
use lopdf::{Document, Object, ObjectId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlattenMode {
    /// What a viewer shows on screen.
    Display,
    /// What a viewer would print: only annotations flagged for printing.
    Print,
}

const HIDDEN: i64 = 1 << 1;
const PRINT: i64 = 1 << 2;
const NO_VIEW: i64 = 1 << 5;

const FAILED: &str = "Cannot flatten this PDF";

fn save(mut document: Document) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    document.save_to(&mut out).map_err(|_| FAILED.to_owned())?;
    Ok(out)
}

fn annotations(document: &Document, page: ObjectId) -> Vec<Object> {
    document
        .get_dictionary(page)
        .and_then(|page| page.get(b"Annots"))
        .ok()
        .and_then(|entry| document.dereference(entry).ok())
        .and_then(|(_, object)| object.as_array().ok().cloned())
        .unwrap_or_default()
}

/// Ready the annotations for PDFium: pop-up windows are dropped, and in
/// display mode the print flag follows on-screen visibility.
pub fn prepare(bytes: &[u8], mode: FlattenMode) -> Result<Vec<u8>, String> {
    let mut document = Document::load_mem(bytes).map_err(|_| FAILED.to_owned())?;
    for page in document.get_pages().into_values().collect::<Vec<_>>() {
        let mut kept = Vec::new();
        for entry in annotations(&document, page) {
            let Ok((id, object)) = document.dereference(&entry) else {
                continue;
            };
            let Ok(mut annotation) = object.as_dict().cloned() else {
                continue;
            };
            if annotation
                .get(b"Subtype")
                .and_then(Object::as_name)
                .is_ok_and(|kind| kind == b"Popup")
            {
                continue;
            }
            if mode == FlattenMode::Display {
                let flags = annotation
                    .get(b"F")
                    .and_then(Object::as_i64)
                    .unwrap_or_default();
                let visible = flags & (HIDDEN | NO_VIEW) == 0;
                annotation.set(
                    "F",
                    if visible {
                        flags | PRINT
                    } else {
                        flags & !PRINT
                    },
                );
            }
            kept.push(match id {
                Some(id) => {
                    document.objects.insert(id, Object::Dictionary(annotation));
                    Object::Reference(id)
                }
                None => Object::Dictionary(annotation),
            });
        }
        if let Ok(dictionary) = document.get_dictionary_mut(page)
            && dictionary.has(b"Annots")
        {
            dictionary.set("Annots", kept);
        }
    }
    save(document)
}

/// Remove what PDFium leaves behind: remaining annotations (links have no
/// appearance to bake), the form and the editable-markup records.
pub fn finish(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut document = Document::load_mem(bytes).map_err(|_| FAILED.to_owned())?;
    for page in document.get_pages().into_values().collect::<Vec<_>>() {
        if let Ok(dictionary) = document.get_dictionary_mut(page) {
            dictionary.remove(b"Annots");
        }
    }
    if let Ok(catalog) = document.catalog_mut() {
        catalog.remove(b"AcroForm");
        catalog.remove(b"NeedsRendering");
    }
    pdf_markup_record::strip(&mut document);
    document.prune_objects();
    save(document)
}
