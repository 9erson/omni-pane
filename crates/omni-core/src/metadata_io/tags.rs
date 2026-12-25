//! The shared metadata fields of audio files, over `audio_tags` (#632).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::edit::{EditField, FieldEdit, MetadataPatch};
use crate::audio_tags::{self, Field, TagPatch};
use crate::jobs::JobStage;

pub(super) const FIELDS: [EditField; 6] = [
    EditField::Title,
    EditField::Author,
    EditField::Album,
    EditField::Year,
    EditField::Comment,
    EditField::Copyright,
];

fn tag(field: EditField) -> Option<Field> {
    Some(match field {
        EditField::Title => Field::Title,
        EditField::Author => Field::Artist,
        EditField::Album => Field::Album,
        EditField::Year => Field::Year,
        EditField::Comment => Field::Comment,
        EditField::Copyright => Field::Copyright,
        _ => return None,
    })
}

fn tag_patch(patch: &MetadataPatch) -> TagPatch {
    let mut tags = TagPatch::default();
    for (field, edit) in &patch.fields {
        match (tag(*field), edit) {
            (Some(field), FieldEdit::Set(value)) => tags.set(field, value.clone()),
            (Some(field), FieldEdit::Clear) => tags.clear(field),
            (None, _) => {}
        }
    }
    tags
}

pub(super) fn validate(field: EditField, edit: &FieldEdit) -> Result<(), String> {
    let mut patch = MetadataPatch::default();
    patch.fields.insert(field, edit.clone());
    tag_patch(&patch).validate()
}

pub(super) fn read(path: &Path) -> Result<BTreeMap<EditField, String>, String> {
    let mut tags = audio_tags::read(path)?;
    Ok(FIELDS
        .into_iter()
        .filter_map(|field| Some((field, tags.fields.remove(&tag(field)?)?)))
        .collect())
}

pub(super) fn stage(
    source: &Path,
    patch: &MetadataPatch,
    stage: &JobStage,
) -> Result<PathBuf, String> {
    audio_tags::stage_tagged(source, &tag_patch(patch), stage)
}
