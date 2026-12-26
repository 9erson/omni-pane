//! Writing a score out beside its file (#670). The app supplies the formats
//! that need the engraver; the `.mxl` package is made here.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;

use super::source_of;
use crate::jobs::{Collision, ConcurrencyClass, Job, JobContext, JobKind, JobStage};

const CONTAINER: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<container>
  <rootfiles>
    <rootfile full-path="score.musicxml" media-type="application/vnd.recordare.musicxml+xml"/>
  </rootfiles>
</container>
"#;

/// `musicxml`, which is UTF-8 whatever it declares, as a compressed `.mxl`
/// package.
pub fn mxl_package(musicxml: &str) -> Result<Vec<u8>, String> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default();
    let members = [
        // First and uncompressed, so the format can be told from its head.
        ("mimetype", "application/vnd.recordare.musicxml", stored),
        ("META-INF/container.xml", CONTAINER, deflated),
        ("score.musicxml", musicxml, deflated),
    ];
    for (name, content, options) in members {
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        zip.write_all(content.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    Ok(zip.finish().map_err(|e| e.to_string())?.into_inner())
}

/// Write `convert` of a score's MusicXML as `<name>.<extension>` beside
/// `source`, numbered when that name is taken. The text is `draft`, for a
/// document being edited, else what the file holds.
pub fn export_job(
    source: PathBuf,
    extension: &'static str,
    title: &'static str,
    draft: Option<String>,
    convert: impl Fn(&JobContext, &str) -> Result<Vec<u8>, String> + Send + Sync + 'static,
) -> Job {
    sibling_job(
        JobKind::Convert,
        source,
        title,
        draft,
        move |ctx, source, text| Ok((source.with_extension(extension), convert(ctx, text)?)),
    )
}

/// A job that turns a score's MusicXML into a new file, given the source and
/// the text. The file gets the returned name, numbered when it is taken.
pub(super) fn sibling_job(
    kind: JobKind,
    source: PathBuf,
    title: &'static str,
    draft: Option<String>,
    convert: impl Fn(&JobContext, &Path, &str) -> Result<(PathBuf, Vec<u8>), String>
    + Send
    + Sync
    + 'static,
) -> Job {
    Job::new(
        kind,
        ConcurrencyClass::CpuBounded,
        title,
        vec![source],
        move |ctx, source| {
            let text = match &draft {
                Some(draft) => draft.clone(),
                None => source_of(source)?,
            };
            let (wanted, bytes) = convert(ctx, source, &text)?;
            ctx.check()?;
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            // Keep the destination's extension on the staged file, so a
            // crash leftover still reads as the format it holds.
            let mut name = std::ffi::OsString::from("score");
            if let Some(ext) = wanted.extension() {
                name.push(".");
                name.push(ext);
            }
            let staged = stage.file(&name.to_string_lossy());
            std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
            ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
            Ok(())
        },
    )
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;
