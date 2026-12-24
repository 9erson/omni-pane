use super::*;
use crate::document_text::preserves;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

/// Ignore run splits, but count changes in either direction between
/// inherited and explicitly authored properties.
pub fn is_dirty(original: &RtfDocument, draft: &Document) -> bool {
    !preserves(&original.model, draft) || !preserves(draft, &original.model)
}

/// Replace an existing RTF document, keeping the original bytes for a
/// semantically unchanged draft.
pub fn save_rtf(path: &Path, model: &Document) -> Result<RtfDocument> {
    save_rtf_guarded(path, model, &mut |_| Ok(()))
}

/// Run the caller's conflict check before reading and immediately before
/// publishing the verified stage, as in the ODT save path.
pub fn save_rtf_guarded(
    path: &Path,
    model: &Document,
    guard: &mut dyn FnMut(Option<&Path>) -> Result<()>,
) -> Result<RtfDocument> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rtf")),
        "Choose a .rtf filename"
    );
    ensure!(fs::symlink_metadata(path)?.is_file(), "Not a regular file");
    guard(None)?;
    let file = File::open(path)?;
    let permissions = file.metadata()?.permissions();
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let original = read_rtf(&bytes)?;
    if let SaveVerdict::CopyOnly { reason } = save_verdict(&original) {
        anyhow::bail!("{reason}");
    }
    if !is_dirty(&original, model) {
        return Ok(original);
    }
    ensure!(!permissions.readonly(), "This RTF document is read-only");
    let encoded = write_rtf(model)?;
    let mut stage = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    stage.write_all(encoded.as_bytes())?;
    stage.as_file().set_permissions(permissions)?;
    stage.as_file().sync_all()?;
    let verified = read_rtf(&fs::read(stage.path())?)?;
    ensure!(
        save_verdict(&verified) == SaveVerdict::Editable && preserves(model, &verified.model),
        "RTF verification failed; the original file is unchanged"
    );
    guard(Some(stage.path()))?;
    stage.persist(path)?;
    Ok(verified)
}
