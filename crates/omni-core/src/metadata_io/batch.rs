//! One edit over many files (#651): which fields to show, what they share,
//! and the part of a change each file's format can take.

use std::collections::BTreeMap;

use super::edit::{EditField, EditTarget, MetadataPatch};

/// The order fields are shown in for a selection of different formats.
const ORDER: [EditField; 15] = {
    use EditField::*;
    [
        Title,
        Author,
        Subject,
        Description,
        Keywords,
        Copyright,
        Album,
        Year,
        Comment,
        Publisher,
        LastModifiedBy,
        Language,
        DateTaken,
        Creator,
        Producer,
    ]
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shared {
    /// Every file that can hold the field has this value, maybe empty.
    Same(String),
    Mixed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchField {
    pub field: EditField,
    pub value: Shared,
    /// How many of the files can hold the field.
    pub files: usize,
}

pub fn merge(files: &[(EditTarget, BTreeMap<EditField, String>)]) -> Vec<BatchField> {
    let same_format = files.windows(2).all(|pair| pair[0].0 == pair[1].0);
    let order = match files.first() {
        Some((target, _)) if same_format => target.fields(),
        _ => &ORDER,
    };
    order
        .iter()
        .filter_map(|&field| {
            let mut values = files
                .iter()
                .filter(|(target, _)| target.fields().contains(&field))
                .map(|(_, values)| values.get(&field).map_or("", String::as_str));
            let first = values.next()?;
            let mut count = 1;
            let mut mixed = false;
            for value in values {
                count += 1;
                mixed |= value != first;
            }
            Some(BatchField {
                field,
                value: match mixed {
                    true => Shared::Mixed,
                    false => Shared::Same(first.to_owned()),
                },
                files: count,
            })
        })
        .collect()
}

/// The part of `patch` a `target` file can store. Fields it has no place for
/// and strips it cannot do are left out.
pub fn patch_for(target: EditTarget, patch: &MetadataPatch) -> MetadataPatch {
    let mut own = patch.clone();
    own.fields
        .retain(|field, _| target.fields().contains(field));
    own.strip = own.strip.filter(|scope| target.strips().contains(scope));
    own
}

/// Whether `patch` asks for a strip that a `target` file cannot do.
pub fn strip_skipped(target: EditTarget, patch: &MetadataPatch) -> bool {
    patch
        .strip
        .is_some_and(|scope| !target.strips().contains(&scope))
}
