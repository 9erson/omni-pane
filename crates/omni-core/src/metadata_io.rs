//! One normalized metadata schema for every file family (#644): a structured
//! JSON report per file and a CSV or JSON manifest for a selection. Readers
//! only read; the job publishes new files and never replaces one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

use crate::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};
use crate::tools::{ToolId, ToolRegistry};

mod batch;
mod edit;
#[cfg(test)]
mod edit_tests;
mod exiftool;
mod package;
mod raster;
mod readers;
mod tags;
#[cfg(test)]
mod tests;
mod video;
#[cfg(test)]
mod video_tests;

pub use batch::{BatchField, Shared, merge, patch_for, strip_skipped};
pub use edit::{
    EditField, EditTarget, Engine, Engines, FieldEdit, MetadataPatch, StripScope, read_editable,
    read_editable_with, stage_edited, stage_edited_with,
};
pub use package::PackageKind;
pub use raster::{
    ImageKind, ImageMetadataWriter, ImageWrite, native_image_writer, strip_drops_images,
};
pub use video::VideoKind;

pub const SCHEMA: &str = "omni-pane.metadata/1";

/// Shared edit-test helpers: children [`edit_tests`] and [`video_tests`]
/// drive the same stage/read round-trip.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn patch(fields: &[(EditField, &str)]) -> MetadataPatch {
        let mut patch = MetadataPatch::default();
        for (field, value) in fields {
            patch.set(*field, value);
        }
        patch
    }

    pub(crate) fn staged(
        source: &Path,
        patch: &MetadataPatch,
    ) -> Result<(JobStage, PathBuf), String> {
        let stage = JobStage::beside(source).unwrap();
        let staged = stage_edited(source, patch, native_image_writer(), &stage)?;
        Ok((stage, staged))
    }

    pub(crate) fn read(path: &Path) -> BTreeMap<EditField, String> {
        read_editable(path, native_image_writer()).unwrap()
    }
}

/// Filesystem facts. Names only: a report never records where the file lives.
#[derive(Clone, Debug, Serialize)]
pub struct FileFacts {
    pub name: String,
    pub extension: String,
    pub category: &'static str,
    pub bytes: u64,
    pub created: Option<String>,
    pub modified: Option<String>,
}

/// A format's own block of rows, such as EXIF or XMP, in file order.
#[derive(Clone, Debug, Serialize)]
pub struct Group {
    pub name: String,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Entry {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct MetadataDocument {
    pub schema: &'static str,
    pub file: FileFacts,
    /// Descriptive fields under canonical names: `Title`, `Author`,
    /// `Subject`, `Description`, `Keywords`, `Copyright`, `CreatorTool`,
    /// `CreatedDate`, `ModifiedDate`, `Language`, `Comment`, `Album`,
    /// `Track` and `GpsCoordinates`.
    pub fields: BTreeMap<String, String>,
    /// Read-only facts such as `width`, `pages` or `duration_seconds`.
    pub technical: BTreeMap<String, String>,
    pub groups: Vec<Group>,
    /// What could not be read.
    pub warnings: Vec<String>,
}

impl MetadataDocument {
    /// Keep the first value offered for `name`; blanks are ignored.
    fn field(&mut self, name: &str, value: impl AsRef<str>) {
        let value = value.as_ref().trim();
        if !value.is_empty() {
            self.fields
                .entry(name.into())
                .or_insert_with(|| value.into());
        }
    }

    fn fact(&mut self, name: &str, value: impl ToString) {
        self.technical.insert(name.into(), value.to_string());
    }

    fn group(&mut self, name: &str, rows: impl IntoIterator<Item = (String, String)>) {
        let entries: Vec<Entry> = rows
            .into_iter()
            .map(|(name, value)| Entry { name, value })
            .collect();
        if !entries.is_empty() {
            self.groups.push(Group {
                name: name.into(),
                entries,
            });
        }
    }

    pub fn to_json(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec_pretty(self).map_err(|e| e.to_string())
    }
}

fn time(time: std::io::Result<std::time::SystemTime>) -> Option<String> {
    let since = time.ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(i64::try_from(since.as_secs()).ok()?, 0)
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// Read one file. Blocking: call off the main thread. Without `engines`,
/// video streams are not probed.
pub fn read(
    path: &Path,
    engines: Option<&ToolRegistry>,
    cancelled: &dyn Fn() -> bool,
) -> Result<MetadataDocument, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Unable to read the file: {e}"))?;
    if !meta.is_file() {
        return Err("Not a regular file".into());
    }
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut document = MetadataDocument {
        schema: SCHEMA,
        file: FileFacts {
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            category: readers::category(&extension),
            extension,
            bytes: meta.len(),
            created: time(meta.created()),
            modified: time(meta.modified()),
        },
        fields: BTreeMap::new(),
        technical: BTreeMap::new(),
        groups: Vec::new(),
        warnings: Vec::new(),
    };
    // A file that cannot be opened is a failure; one that cannot be parsed
    // still reports its filesystem facts.
    std::fs::File::open(path).map_err(|e| format!("Unable to read the file: {e}"))?;
    if let Err(reason) = readers::read_into(&mut document, path, engines, cancelled) {
        document.warnings.push(reason);
    }
    Ok(document)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestFormat {
    Csv,
    Json,
}

impl ManifestFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

/// Manifest columns after `Name`, `Category`, `Extension`, `Bytes` and
/// `Modified`: a heading and the `fields` or `technical` key it shows.
const COLUMNS: [(&str, &str); 14] = [
    ("Width", "width"),
    ("Height", "height"),
    ("Duration (s)", "duration_seconds"),
    ("Pages", "pages"),
    ("Title", "Title"),
    ("Author", "Author"),
    ("Subject", "Subject"),
    ("Description", "Description"),
    ("Keywords", "Keywords"),
    ("Copyright", "Copyright"),
    ("Created", "CreatedDate"),
    ("Creator Tool", "CreatorTool"),
    ("Camera", "camera"),
    ("Codec", "codec"),
];

/// Spreadsheets run a cell that starts like this as a formula.
pub(crate) fn neutralize(cell: String) -> String {
    if cell.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{cell}")
    } else {
        cell
    }
}

fn csv_row(path: &Path, read: &Result<MetadataDocument, String>) -> Vec<String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut row = vec![name.into_owned()];
    match read {
        Ok(doc) => {
            row.extend([
                doc.file.category.to_owned(),
                doc.file.extension.clone(),
                doc.file.bytes.to_string(),
                doc.file.modified.clone().unwrap_or_default(),
            ]);
            row.extend(COLUMNS.iter().map(|(_, key)| {
                doc.fields
                    .get(*key)
                    .or_else(|| doc.technical.get(*key))
                    .cloned()
                    .unwrap_or_default()
            }));
            let gps = doc.fields.contains_key("GpsCoordinates");
            row.push(if gps { "yes" } else { "no" }.into());
            row.push(doc.warnings.join("; "));
            row.push(String::new());
        }
        Err(error) => {
            row.resize(COLUMNS.len() + 7, String::new());
            row.push(error.clone());
        }
    }
    row.into_iter().map(neutralize).collect()
}

/// Every path in order, one failure never stopping the rest. Returns the
/// manifest and how many files could not be read.
pub fn manifest(
    paths: &[PathBuf],
    format: ManifestFormat,
    engines: Option<&ToolRegistry>,
    cancelled: &dyn Fn() -> bool,
    mut progress: impl FnMut(f32),
) -> Result<(Vec<u8>, usize), String> {
    let mut failed = 0;
    let mut rows = vec![
        ["Name", "Category", "Extension", "Bytes", "Modified"]
            .into_iter()
            .chain(COLUMNS.iter().map(|(heading, _)| *heading))
            .chain(["GPS", "Warnings", "Error"])
            .map(str::to_owned)
            .collect::<Vec<_>>(),
    ];
    let mut entries = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        if cancelled() {
            return Err("Cancelled".into());
        }
        let read = read(path, engines, cancelled);
        failed += usize::from(read.is_err());
        match format {
            ManifestFormat::Csv => rows.push(csv_row(path, &read)),
            ManifestFormat::Json => entries.push(match read {
                Ok(doc) => serde_json::to_value(doc).map_err(|e| e.to_string())?,
                Err(error) => serde_json::json!({
                    "file": {"name": path.file_name().unwrap_or_default().to_string_lossy()},
                    "error": error,
                }),
            }),
        }
        progress((index + 1) as f32 / paths.len() as f32);
    }
    let bytes = match format {
        ManifestFormat::Csv => crate::csv::serialize_delimited(&rows, ',').into_bytes(),
        ManifestFormat::Json => serde_json::to_vec_pretty(&entries).map_err(|e| e.to_string())?,
    };
    Ok((bytes, failed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportShape {
    /// One file's full report.
    Document,
    /// A table or list over a selection.
    Manifest(ManifestFormat),
}

/// The export as one managed job publishing `wanted`, which must be free.
pub fn job(sources: Vec<PathBuf>, shape: ExportShape, wanted: PathBuf) -> Job {
    let title = match shape {
        ExportShape::Document => "Export Metadata",
        ExportShape::Manifest(_) => "Export Selection Metadata",
    };
    let first = sources.first().cloned().unwrap_or_default();
    Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        title,
        vec![first],
        move |ctx, source| {
            let engines = crate::tools::registry();
            let cancelled = || ctx.is_cancelled();
            // Only look for an engine a source could use.
            let engines = sources
                .iter()
                .any(|p| {
                    let needs = match EditTarget::of(p) {
                        Some(EditTarget::External { .. }) => ToolId::ExifTool,
                        _ if readers::is_video(p) => ToolId::Ffprobe,
                        _ => return false,
                    };
                    engines.command(needs).is_ok()
                })
                .then_some(engines);
            let (bytes, failed) = match shape {
                ExportShape::Document => (read(source, engines, &cancelled)?.to_json()?, 0),
                ExportShape::Manifest(format) => {
                    manifest(&sources, format, engines, &cancelled, |done| {
                        ctx.fraction(done)
                    })?
                }
            };
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file("metadata");
            std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
            ctx.publish(&staged, &wanted, Collision::Refuse)?;
            if let ExportShape::Manifest(_) = shape {
                let total = sources.len();
                ctx.completion_message(match failed {
                    0 => format!("Exported metadata of {total} files"),
                    _ => format!(
                        "Exported metadata of {} of {total} files; {failed} unreadable",
                        total - failed
                    ),
                });
            }
            Ok(())
        },
    )
}
