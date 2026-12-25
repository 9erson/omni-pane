//! Whether what was appended after a signature is only more signing. Anything
//! this can't account for counts as a content change.

use lopdf::{Dictionary, Document, Object, ObjectId};

/// `later` extends `earlier` with signature fields and their bookkeeping only.
pub(super) fn only_signing(earlier: &[u8], later: &[u8]) -> bool {
    let (Ok(old), Ok(new)) = (Document::load_mem(earlier), Document::load_mem(later)) else {
        return false;
    };
    let root = |doc: &Document| doc.trailer.get(b"Root").and_then(Object::as_reference).ok();
    let catalog = root(&old);
    if catalog != root(&new) {
        return false;
    }
    let revision = Revision {
        old: &old,
        new: &new,
    };
    old.objects.iter().all(|(&id, before)| {
        // Cross-reference and object streams are containers.
        if before
            .type_name()
            .is_ok_and(|name| name == b"XRef" || name == b"ObjStm")
        {
            return true;
        }
        let Some(after) = new.objects.get(&id) else {
            return false;
        };
        before == after
            || match (before, after) {
                (Object::Dictionary(b), Object::Dictionary(a)) if Some(id) == catalog => {
                    revision.same_but(b, a, &[b"AcroForm"]) && revision.form_entry(b, a)
                }
                (Object::Dictionary(b), Object::Dictionary(a)) if b.has_type(b"Page") => {
                    revision.same_but(b, a, &[b"Annots"]) && revision.appended(b, a, b"Annots")
                }
                (Object::Dictionary(b), Object::Dictionary(a)) if b.has(b"Fields") => {
                    revision.form(b, a)
                }
                // A field left empty for someone to sign.
                (Object::Dictionary(b), Object::Dictionary(a)) => {
                    is_signature_field(b)
                        && !b.has(b"V")
                        && revision.same_but(b, a, &[b"V", b"AP", b"F"])
                }
                // An indirect Annots or Fields list.
                (Object::Array(b), Object::Array(a)) => revision.extends(b, a),
                _ => false,
            }
    })
}

fn is_signature_field(dict: &Dictionary) -> bool {
    dict.get(b"FT")
        .and_then(Object::as_name)
        .is_ok_and(|name| name == b"Sig")
}

struct Revision<'a> {
    old: &'a Document,
    new: &'a Document,
}

impl Revision<'_> {
    fn same_but(&self, before: &Dictionary, after: &Dictionary, keys: &[&[u8]]) -> bool {
        let rest = |a: &Dictionary, b: &Dictionary| {
            a.iter()
                .filter(|(key, _)| !keys.contains(&key.as_slice()))
                .all(|(key, value)| b.get(key).is_ok_and(|other| other == value))
        };
        rest(before, after) && rest(after, before)
    }

    /// Only new signature widgets were added to the end of the list.
    fn extends(&self, before: &[Object], after: &[Object]) -> bool {
        after.starts_with(before)
            && after[before.len()..].iter().all(|item| {
                item.as_reference().is_ok_and(|id: ObjectId| {
                    self.new.get_dictionary(id).is_ok_and(is_signature_field)
                })
            })
    }

    fn appended(&self, before: &Dictionary, after: &Dictionary, key: &[u8]) -> bool {
        let list = |doc: &Document, dict: &Dictionary| match dict.get(key) {
            Ok(value) => doc
                .dereference(value)
                .ok()
                .and_then(|(_, value)| value.as_array().ok().cloned()),
            Err(_) => Some(Vec::new()),
        };
        match (list(self.old, before), list(self.new, after)) {
            (Some(before), Some(after)) => self.extends(&before, &after),
            _ => false,
        }
    }

    fn form(&self, before: &Dictionary, after: &Dictionary) -> bool {
        self.same_but(before, after, &[b"Fields", b"SigFlags"])
            && self.appended(before, after, b"Fields")
    }

    /// The catalog's `AcroForm`, whether written inline or by reference.
    fn form_entry(&self, before: &Dictionary, after: &Dictionary) -> bool {
        let form = |doc: &Document, dict: &Dictionary| match dict.get(b"AcroForm") {
            Ok(value) => doc
                .dereference(value)
                .ok()
                .and_then(|(_, value)| value.as_dict().ok().cloned()),
            Err(_) => Some(Dictionary::new()),
        };
        match (form(self.old, before), form(self.new, after)) {
            (Some(before), Some(after)) => self.form(&before, &after),
            _ => false,
        }
    }
}
