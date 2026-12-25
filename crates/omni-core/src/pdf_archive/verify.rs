//! The built-in PDF/A-2b checklist, run over the finished bytes.

use std::collections::BTreeSet;

use lopdf::{Dictionary, Document, Object};

use super::{fonts, forbidden_action, forbidden_annotation, name_of, resolve, walk};

pub(super) fn uses_filter(dict: &Dictionary, filter: &[u8]) -> bool {
    match dict.get(b"Filter") {
        Ok(Object::Name(name)) => name == filter,
        Ok(Object::Array(items)) => items.iter().any(|i| i.as_name().is_ok_and(|n| n == filter)),
        _ => false,
    }
}

/// Whether drawing operators or colour spaces use CMYK, which the sRGB output
/// intent does not cover.
fn uses_cmyk(doc: &Document) -> bool {
    fn mentions(object: &Object) -> bool {
        match object {
            Object::Name(name) => name == b"DeviceCMYK" || name == b"CMYK",
            Object::Array(items) => items.iter().any(mentions),
            Object::Dictionary(dict) => dict.iter().any(|(_, v)| mentions(v)),
            Object::Stream(stream) => stream.dict.iter().any(|(_, v)| mentions(v)),
            _ => false,
        }
    }
    let draws = |data: &[u8]| {
        lopdf::content::Content::decode(data).is_ok_and(|content| {
            content.operations.iter().any(|op| {
                matches!(op.operator.as_str(), "k" | "K")
                    || (op.operator == "BI" && op.operands.iter().any(mentions))
            })
        })
    };
    doc.objects.values().any(mentions)
        || doc
            .get_pages()
            .into_values()
            .any(|page| draws(&doc.get_page_content(page)))
        || doc.objects.values().any(|object| match object {
            Object::Stream(s)
                if name_of(&s.dict, b"Subtype") == Some(b"Form") || s.dict.has(b"PatternType") =>
            {
                draws(
                    &s.decompressed_content()
                        .unwrap_or_else(|_| s.content.clone()),
                )
            }
            _ => false,
        })
}

fn annotations(doc: &Document, problems: &mut BTreeSet<String>) {
    for page in doc.get_pages().into_values() {
        let list = doc
            .get_dictionary(page)
            .ok()
            .and_then(|p| p.get(b"Annots").ok())
            .and_then(|a| resolve(doc, a).as_array().ok());
        for entry in list.into_iter().flatten() {
            let Ok(dict) = resolve(doc, entry).as_dict() else {
                continue;
            };
            let kind = name_of(dict, b"Subtype").unwrap_or(b"");
            if kind == b"Popup" {
                continue;
            }
            let flags = dict.get(b"F").and_then(Object::as_i64).unwrap_or(0);
            if flags & 4 == 0 || flags & (1 | 2 | 32 | 256) != 0 {
                problems.insert("an annotation is hidden or not printable".into());
            }
            let empty = dict.get(b"Rect").and_then(Object::as_array).is_ok_and(|r| {
                let v: Vec<f32> = r.iter().filter_map(|n| n.as_float().ok()).collect();
                v.len() == 4 && v[0] == v[2] && v[1] == v[3]
            });
            if kind != b"Link" && !empty && !dict.has(b"AP") {
                problems.insert("an annotation has no appearance stream".into());
            }
        }
    }
}

/// Every requirement the file misses, among those checked.
pub fn verify(bytes: &[u8]) -> Result<(), Vec<String>> {
    let mut problems = BTreeSet::new();
    if !bytes.starts_with(b"%PDF-1.7\n%")
        || !bytes
            .get(10..14)
            .is_some_and(|m| m.iter().all(|&b| b >= 128))
    {
        problems.insert("the header is not PDF 1.7 with a binary marker".to_owned());
    }
    let Ok(doc) = Document::load_mem(bytes) else {
        return Err(vec!["the file cannot be read".into()]);
    };
    if doc.is_encrypted() || doc.was_encrypted() || doc.trailer.has(b"Encrypt") {
        problems.insert("it is encrypted".into());
    }
    if !doc.trailer.has(b"ID") {
        problems.insert("the file has no identifier".into());
    }
    let catalog = doc.catalog().ok();
    let entry = |key: &[u8]| {
        catalog
            .and_then(|c| c.get(key).ok())
            .map(|o| resolve(&doc, o))
    };
    let xmp = entry(b"Metadata")
        .and_then(|o| o.as_stream().ok())
        .filter(|s| !s.dict.has(b"Filter"))
        .map(|s| String::from_utf8_lossy(&s.content).into_owned());
    if !xmp.is_some_and(|x| {
        x.contains("<pdfaid:part>2</pdfaid:part>")
            && x.contains("<pdfaid:conformance>B</pdfaid:conformance>")
    }) {
        problems.insert("the PDF/A-2b XMP packet is missing".into());
    }
    let intent = entry(b"OutputIntents")
        .and_then(|o| o.as_array().ok())
        .into_iter()
        .flatten()
        .filter_map(|i| resolve(&doc, i).as_dict().ok())
        .any(|i| {
            name_of(i, b"S") == Some(b"GTS_PDFA1")
                && i.get(b"DestOutputProfile")
                    .ok()
                    .and_then(|p| resolve(&doc, p).as_stream().ok())
                    .is_some_and(|s| {
                        let data = s
                            .decompressed_content()
                            .unwrap_or_else(|_| s.content.clone());
                        s.dict.get(b"N").and_then(Object::as_i64).ok() == Some(3)
                            && data.get(36..40) == Some(b"acsp".as_slice())
                    })
        });
    if !intent {
        problems.insert("the sRGB output intent is missing".into());
    }
    for object in doc.objects.values() {
        if let Object::Stream(s) = object {
            if s.dict.has(b"F") || s.dict.has(b"FFilter") {
                problems.insert("a stream points at an external file".into());
            }
            if uses_filter(&s.dict, b"LZWDecode") {
                problems.insert("a stream uses LZW".into());
            }
            if uses_filter(&s.dict, b"JPXDecode") {
                problems.insert("JPEG 2000 images cannot be checked".into());
            }
            if name_of(&s.dict, b"Subtype") == Some(b"PS") || s.dict.has(b"PS") {
                problems.insert("it embeds PostScript".into());
            }
        }
        walk(object, &mut |dict| {
            if forbidden_action(dict) || dict.has(b"AA") || dict.has(b"JS") {
                problems.insert("a JavaScript or forbidden action remains".into());
            }
            if forbidden_annotation(dict) || dict.has(b"EmbeddedFiles") {
                problems.insert("multimedia or attached files remain".into());
            }
            if fonts::is_font(dict) && !fonts::embedded(&doc, dict) {
                let base = name_of(dict, b"BaseFont").unwrap_or(b"unnamed");
                problems.insert(format!(
                    "font {} is not embedded",
                    String::from_utf8_lossy(base)
                ));
            }
        });
    }
    if uses_cmyk(&doc) {
        problems.insert("it uses device CMYK colour, which needs a CMYK profile".into());
    }
    annotations(&doc, &mut problems);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.into_iter().collect())
    }
}
