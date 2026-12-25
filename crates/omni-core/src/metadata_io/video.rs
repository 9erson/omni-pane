//! Video container tags (#651), rewritten by an FFmpeg stream copy into a
//! private file. The copy is refused unless every stream is still there, every
//! video and audio packet hashes the same, and no tag it was not asked to
//! change has gone.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::edit::{EditField, Engines, FieldEdit, MetadataPatch};
use crate::jobs::JobStage;
use crate::tools::{ToolCommand, ToolId, ToolLimits};

pub(super) const FIELDS: [EditField; 7] = [
    EditField::Title,
    EditField::Author,
    EditField::Album,
    EditField::Year,
    EditField::Comment,
    EditField::Copyright,
    EditField::Description,
];

/// Rewriting the container itself changes these.
const VOLATILE: [&str; 6] = [
    "encoder",
    "duration",
    "major_brand",
    "minor_version",
    "compatible_brands",
    "creation_time",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoKind {
    Mp4,
    Mov,
    Matroska,
}

impl VideoKind {
    pub(super) fn of(extension: &str) -> Option<Self> {
        match extension {
            "mp4" | "m4v" => Some(Self::Mp4),
            "mov" => Some(Self::Mov),
            "mkv" => Some(Self::Matroska),
            _ => None,
        }
    }

    fn muxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Matroska => "matroska",
        }
    }
}

/// The container key of a field, as FFmpeg names it.
fn key(field: EditField) -> Option<&'static str> {
    Some(match field {
        EditField::Title => "title",
        EditField::Author => "artist",
        EditField::Album => "album",
        EditField::Year => "date",
        EditField::Comment => "comment",
        EditField::Copyright => "copyright",
        EditField::Description => "description",
        _ => return None,
    })
}

pub(super) fn validate(field: EditField, edit: &FieldEdit) -> Result<(), String> {
    if field == EditField::Year {
        return super::tags::validate(field, edit);
    }
    match edit {
        FieldEdit::Set(text)
            if text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) =>
        {
            Err("Text holds control characters a container cannot store".into())
        }
        _ => Ok(()),
    }
}

/// The arguments of the remux. Every value is one argument after a fixed key,
/// so nothing a user types can become an option or a file name.
pub(super) fn remux_args(
    source: &Path,
    output: &Path,
    kind: VideoKind,
    patch: &MetadataPatch,
    custom_keys: bool,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-i".into(), source.into()];
    // A strip keeps only picture and sound: subtitle, data and attachment
    // tracks, cover art and chapters can all carry who and where.
    let streams: &[&str] = match patch.strip {
        Some(_) => &["-map", "0:V?", "-map", "0:a?", "-map_chapters", "-1"],
        None => &["-map", "0", "-map_chapters", "0"],
    };
    args.extend(streams.iter().map(OsString::from));
    args.extend(["-c", "copy", "-copy_unknown"].map(OsString::from));
    let metadata: &[&str] = match patch.strip {
        // Everything goes, stream languages included in the copy back.
        Some(_) => &["-map_metadata", "-1", "-fflags", "+bitexact"],
        None => &["-map_metadata", "0"],
    };
    args.extend(metadata.iter().map(OsString::from));
    for (field, edit) in &patch.fields {
        let Some(key) = key(*field) else { continue };
        let value = match edit {
            FieldEdit::Set(value) => value.as_str(),
            FieldEdit::Clear => "",
        };
        args.push("-metadata".into());
        args.push(format!("{key}={value}").into());
    }
    let flags = match (kind, custom_keys) {
        (VideoKind::Matroska, _) => None,
        (_, true) => Some("+faststart+use_metadata_tags"),
        (_, false) => Some("+faststart"),
    };
    if let Some(flags) = flags {
        args.extend(["-movflags", flags].map(OsString::from));
    }
    args.extend(["-f", kind.muxer()].map(OsString::from));
    args.push(output.into());
    args
}

#[derive(Debug)]
struct Probe {
    /// `type/codec` of every stream, in order.
    streams: Vec<String>,
    chapters: usize,
    /// Container tags, keys lowercased.
    tags: BTreeMap<String, String>,
}

fn command(engines: &Engines, id: ToolId) -> Result<ToolCommand, String> {
    engines.tools.command(id).map_err(|e| e.to_string())
}

fn limits(max_output_bytes: u64) -> ToolLimits {
    ToolLimits {
        timeout: Duration::from_secs(2 * 60 * 60),
        max_output_bytes,
    }
}

fn probe(path: &Path, engines: &Engines) -> Result<Probe, String> {
    let output = command(engines, ToolId::Ffprobe)?
        .args([
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-show_chapters",
        ])
        .arg("-i")
        .arg(path)
        .run(&limits(8 * 1024 * 1024), engines.cancelled)
        .map_err(|e| e.to_string())?;
    let root: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
    let streams = root["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let kind = match s["disposition"]["attached_pic"].as_i64() {
                Some(1) => "cover".to_owned(),
                _ => text(&s["codec_type"]),
            };
            format!("{kind}/{}", text(&s["codec_name"]))
        })
        .collect();
    let chapters = root["chapters"].as_array().map_or(0, Vec::len);
    let tags = root["format"]["tags"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.to_ascii_lowercase(), text(value)))
        .collect();
    Ok(Probe {
        streams,
        chapters,
        tags,
    })
}

/// One hash per video and audio stream over its packets as stored.
fn packet_hashes(path: &Path, engines: &Engines, stage: &JobStage) -> Result<String, String> {
    let report = stage.file("streamhash");
    command(engines, ToolId::Ffmpeg)?
        .arg("-y")
        .arg("-i")
        .arg(path)
        .args(["-map", "0:V?", "-map", "0:a?", "-c", "copy"])
        .args(["-f", "streamhash", "-hash", "md5"])
        .arg(&report)
        .run(&limits(1024 * 1024), engines.cancelled)
        .map_err(|e| e.to_string())?;
    let hashes = fs::read_to_string(&report).map_err(|e| e.to_string())?;
    fs::remove_file(&report).map_err(|e| e.to_string())?;
    Ok(hashes)
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| e.to_string())
}

/// QuickTime keys such as a camera's location survive only as custom keys,
/// and MOV has no standard place for a description or keywords at all.
fn needs_custom_keys(
    kind: VideoKind,
    patch: &MetadataPatch,
    held: &BTreeMap<String, String>,
) -> bool {
    let kept = |key: &str| patch.strip.is_none() && held.contains_key(key);
    let mov = kind == VideoKind::Mov
        && (kept("description")
            || kept("keywords")
            || matches!(
                patch.fields.get(&EditField::Description),
                Some(FieldEdit::Set(_))
            ));
    kind != VideoKind::Matroska
        && (mov || patch.strip.is_none() && held.keys().any(|key| key.contains('.')))
}

pub(super) fn read(path: &Path, engines: &Engines) -> Result<BTreeMap<EditField, String>, String> {
    let mut tags = probe(&absolute(path)?, engines)?.tags;
    Ok(FIELDS
        .into_iter()
        .filter_map(|field| Some((field, tags.remove(key(field)?)?)))
        .collect())
}

pub(super) fn stage(
    source: &Path,
    staged: &Path,
    kind: VideoKind,
    patch: &MetadataPatch,
    engines: &Engines,
    stage: &JobStage,
) -> Result<(), String> {
    let source = absolute(source)?;
    let staged = absolute(staged)?;
    let before = probe(&source, engines)?;
    let custom_keys = needs_custom_keys(kind, patch, &before.tags);
    let bytes = fs::metadata(&source).map_err(|e| e.to_string())?.len();
    command(engines, ToolId::Ffmpeg)?
        .args(remux_args(&source, &staged, kind, patch, custom_keys))
        .output(&staged)
        .run(
            &limits(bytes + bytes / 4 + 64 * 1024 * 1024),
            engines.cancelled,
        )
        .map_err(|e| e.to_string())?;

    let after = probe(&staged, engines)?;
    let media = |probe: &Probe| {
        let mut streams = probe.streams.clone();
        streams.retain(|s| s.starts_with("video/") || s.starts_with("audio/"));
        streams
    };
    let complete = match patch.strip {
        Some(_) => after.streams.len() == media(&after).len() && after.chapters == 0,
        None => after.streams.len() >= before.streams.len(),
    };
    if media(&before) != media(&after)
        || !complete
        || packet_hashes(&source, engines, stage)? != packet_hashes(&staged, engines, stage)?
    {
        return Err("The copy does not hold the same streams · nothing was changed".into());
    }
    for (field, edit) in &patch.fields {
        let Some(key) = key(*field) else { continue };
        let held = after.tags.get(key);
        let stored = match edit {
            FieldEdit::Set(value) => held == Some(value),
            FieldEdit::Clear => held.is_none_or(String::is_empty),
        };
        if !stored {
            return Err(format!(
                "This container could not store {key}; nothing was written"
            ));
        }
    }
    if patch.strip.is_none() {
        let edited: Vec<&str> = patch.fields.keys().filter_map(|f| key(*f)).collect();
        let lost: Vec<&str> = before
            .tags
            .keys()
            .map(String::as_str)
            .filter(|k| !VOLATILE.contains(k) && !edited.contains(k))
            .filter(|k| after.tags.get(*k) != before.tags.get(*k))
            .collect();
        if !lost.is_empty() {
            return Err(format!(
                "Rewriting would lose the {} tags; nothing was written",
                lost.join(", ")
            ));
        }
    }
    keep_attributes(&source, &staged)
}

/// Give the new file the permissions and Finder attributes of the old one.
fn keep_attributes(source: &Path, staged: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("Unable to keep the file's attributes: {e}");
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let path =
            |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string());
        let (from, to) = (path(source)?, path(staged)?);
        // SAFETY: both are valid NUL-terminated paths and no state is passed.
        let status = unsafe {
            libc::copyfile(
                from.as_ptr(),
                to.as_ptr(),
                std::ptr::null_mut(),
                libc::COPYFILE_XATTR,
            )
        };
        if status != 0 {
            return Err(fail(std::io::Error::last_os_error()));
        }
    }
    let permissions = fs::metadata(source).map_err(fail)?.permissions();
    fs::set_permissions(staged, permissions).map_err(fail)
}
