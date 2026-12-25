//! Optional content ("layers"). Without the catalog's `OCProperties` every
//! layer of a copied page shows, including ones the source hid.

use super::{Copier, resolve};
use lopdf::{Dictionary, Document, Object};

/// Per-configuration lists carried over; visibility is rewritten as `OFF`.
const LISTS: [&str; 4] = ["Order", "RBGroups", "Locked", "AS"];

#[derive(Default)]
pub(super) struct Layers {
    all: Vec<Object>,
    off: Vec<Object>,
    lists: [Vec<Object>; 4],
}

fn array(doc: &Document, dict: &Dictionary, key: &str) -> Vec<Object> {
    dict.get(key.as_bytes())
        .ok()
        .and_then(|value| resolve(doc, value))
        .and_then(|value| value.as_array().ok())
        .cloned()
        .unwrap_or_default()
}

impl Layers {
    /// Take `source`'s layers through `copier`, so pages and catalog keep
    /// naming the same objects.
    pub(super) fn append(&mut self, source: &Document, copier: &mut Copier<'_>) {
        let dict = |value: &Object| resolve(source, value).and_then(|v| v.as_dict().ok().cloned());
        let Some(properties) = source
            .catalog()
            .ok()
            .and_then(|c| c.get(b"OCProperties").ok())
            .and_then(dict)
        else {
            return;
        };
        let config = properties.get(b"D").ok().and_then(dict).unwrap_or_default();
        let all = array(source, &properties, "OCGs");
        // Normalize to "on unless listed", so sources can be combined.
        let hidden_by_default = config
            .get(b"BaseState")
            .and_then(Object::as_name)
            .is_ok_and(|state| state == b"OFF");
        let off = if hidden_by_default {
            let on = array(source, &config, "ON");
            all.iter().filter(|g| !on.contains(g)).cloned().collect()
        } else {
            array(source, &config, "OFF")
        };
        self.all.extend(all.iter().map(|o| copier.object(o)));
        self.off.extend(off.iter().map(|o| copier.object(o)));
        for (key, list) in LISTS.iter().zip(&mut self.lists) {
            list.extend(array(source, &config, key).iter().map(|o| copier.object(o)));
        }
    }

    pub(super) fn finish(&mut self) -> Option<Dictionary> {
        if self.all.is_empty() {
            return None;
        }
        let mut config = Dictionary::new();
        config.set("OFF", std::mem::take(&mut self.off));
        for (key, list) in LISTS.iter().zip(&mut self.lists) {
            if !list.is_empty() {
                config.set(*key, std::mem::take(list));
            }
        }
        let mut properties = Dictionary::new();
        properties.set("OCGs", std::mem::take(&mut self.all));
        properties.set("D", config);
        Some(properties)
    }
}
