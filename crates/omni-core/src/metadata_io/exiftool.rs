//! Optional Tier 3 adapter (#651): a local ExifTool, for formats the built-in
//! writers do not cover. It only ever sees the private staged copy, and every
//! argument is a fixed tag name with at most one value after `=`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use super::MetadataDocument;
use super::edit::{EditField, Engines, FieldEdit, MetadataPatch, StripScope};
use crate::tools::{ToolId, ToolLimits, ToolRegistry};

pub(super) const FIELDS: [EditField; 5] = [
    EditField::Title,
    EditField::Author,
    EditField::Description,
    EditField::Copyright,
    EditField::Keywords,
];

/// Whether this extension is ExifTool's to write, and if so whether it is a
/// camera original.
pub(super) fn raw(extension: &str) -> Option<bool> {
    match extension {
        "dng" | "cr2" | "cr3" | "nef" | "arw" | "raf" | "orf" | "rw2" | "psd" | "ai" | "eps" => {
            Some(true)
        }
        "gif" | "avif" | "jp2" | "3gp" => Some(false),
        _ => None,
    }
}

fn tag(field: EditField) -> Option<&'static str> {
    Some(match field {
        EditField::Title => "XMP-dc:Title",
        EditField::Author => "XMP-dc:Creator",
        EditField::Description => "XMP-dc:Description",
        EditField::Copyright => "XMP-dc:Rights",
        EditField::Keywords => "XMP-dc:Subject",
        _ => return None,
    })
}

/// Where QuickTime, 3GP and IPTC keep a location outside the GPS group.
const LOCATION_DELETES: [&str; 7] = [
    "-UserData:GPSCoordinates=",
    "-ItemList:GPSCoordinates=",
    "-Keys:GPSCoordinates=",
    "-UserData:LocationInformation=",
    "-Keys:Location*=",
    "-XMP-iptcExt:LocationShown=",
    "-XMP-iptcExt:LocationCreated=",
];

/// Fail while ExifTool still reports any position or place, embedded streams
/// included.
fn verify_no_location(staged: &Path, engines: &Engines) -> Result<(), String> {
    let tags = ["-a", "-ee", "-*gps*", "-*location*"].map(str::to_owned);
    let report = json(staged, &tags, engines.tools, engines.cancelled)?;
    let survived = report.keys().any(|key| {
        let name = key.rsplit(':').next().unwrap_or(key).to_ascii_lowercase();
        name.contains("gps") || name.contains("location")
    });
    match survived {
        true => Err("Location data survived; nothing was saved".into()),
        false => Ok(()),
    }
}

fn keywords(text: &str) -> impl Iterator<Item = &str> {
    text.split([',', ';'])
        .map(str::trim)
        .filter(|k| !k.is_empty())
}

/// The write arguments ahead of the file.
pub(super) fn write_args(patch: &MetadataPatch) -> Vec<OsString> {
    let mut args = vec!["-overwrite_original_in_place".to_owned()];
    match patch.strip {
        Some(StripScope::GpsOnly) => {
            args.extend(["-gps:all=", "-xmp-exif:gps*="].map(str::to_owned));
            args.extend(LOCATION_DELETES.map(str::to_owned));
        }
        // The colour profile and orientation keep the picture looking the same.
        Some(StripScope::AllPersonal) => {
            args.push("-all=".to_owned());
            // `-all=` leaves some QuickTime atoms behind.
            args.extend(LOCATION_DELETES.map(str::to_owned));
            args.extend(["-tagsfromfile", "@", "-icc_profile", "-orientation"].map(str::to_owned));
        }
        None => {}
    }
    for (field, edit) in &patch.fields {
        let Some(tag) = tag(*field) else { continue };
        match edit {
            FieldEdit::Set(text) if *field == EditField::Keywords => {
                args.extend(keywords(text).map(|word| format!("-{tag}={word}")))
            }
            FieldEdit::Set(text) => args.push(format!("-{tag}={text}")),
            FieldEdit::Clear => args.push(format!("-{tag}=")),
        }
    }
    args.into_iter().map(OsString::from).collect()
}

/// ExifTool's JSON for one file, `tags` limiting what it reports.
fn json(
    path: &Path,
    tags: &[String],
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let limits = ToolLimits {
        timeout: Duration::from_secs(120),
        max_output_bytes: 8 * 1024 * 1024,
    };
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let output = tools
        .command(ToolId::ExifTool)
        .map_err(|e| e.to_string())?
        .args(["-charset", "filename=utf8", "-json", "-G1"])
        .args(tags)
        .arg(&path)
        .run(&limits, cancelled)
        .map_err(|e| e.to_string())?;
    let rows: Vec<serde_json::Map<String, serde_json::Value>> =
        serde_json::from_slice(&output.stdout)
            .map_err(|_| "ExifTool returned an unreadable report")?;
    rows.into_iter()
        .next()
        .ok_or_else(|| "ExifTool reported nothing".into())
}

fn shown(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items.iter().map(shown).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

pub(super) fn read(path: &Path, engines: &Engines) -> Result<BTreeMap<EditField, String>, String> {
    let tags: Vec<String> = FIELDS
        .iter()
        .filter_map(|field| Some(format!("-{}", tag(*field)?)))
        .collect();
    let report = json(path, &tags, engines.tools, engines.cancelled)?;
    Ok(FIELDS
        .into_iter()
        .filter_map(|field| Some((field, shown(report.get(tag(field)?)?))))
        .collect())
}

/// Rewrite `staged`, a private copy, and check the fields read back.
pub(super) fn write(staged: &Path, patch: &MetadataPatch, engines: &Engines) -> Result<(), String> {
    let staged = std::path::absolute(staged).map_err(|e| e.to_string())?;
    let bytes = std::fs::metadata(&staged).map_err(|e| e.to_string())?.len();
    let limits = ToolLimits {
        timeout: Duration::from_secs(600),
        max_output_bytes: 2 * bytes + 64 * 1024 * 1024,
    };
    engines
        .tools
        .command(ToolId::ExifTool)
        .map_err(|e| e.to_string())?
        .args(["-charset", "filename=utf8"])
        .args(write_args(patch))
        .arg(&staged)
        .run(&limits, engines.cancelled)
        .map_err(|e| e.to_string())?;
    if patch.strip.is_some() {
        verify_no_location(&staged, engines)?;
    }
    if patch.fields.is_empty() {
        return Ok(());
    }
    let written = read(&staged, engines)?;
    for (field, edit) in &patch.fields {
        let held = written.get(field);
        let stored = match edit {
            FieldEdit::Set(text) if *field == EditField::Keywords => {
                held.is_some_and(|held| keywords(held).eq(keywords(text)))
            }
            FieldEdit::Set(text) => held == Some(text),
            FieldEdit::Clear => held.is_none(),
        };
        if !stored {
            return Err("ExifTool could not store every field; nothing was written".into());
        }
    }
    Ok(())
}

/// Add every tag ExifTool sees to a metadata report.
pub(super) fn describe(
    doc: &mut MetadataDocument,
    path: &Path,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let report = json(path, &[], tools, cancelled)?;
    for field in FIELDS {
        if let Some(value) = tag(field).and_then(|tag| report.get(tag)) {
            let name = format!("{field:?}");
            doc.field(&name, shown(value));
        }
    }
    let rows: Vec<(String, String)> = report
        .iter()
        // File system facts would put the location in the report.
        .filter(|(name, _)| *name != "SourceFile" && !name.starts_with("System:"))
        .map(|(name, value)| (name.clone(), shown(value)))
        .collect();
    doc.group("ExifTool", rows);
    Ok(())
}
