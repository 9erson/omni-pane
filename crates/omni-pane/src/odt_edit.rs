//! In-place ODT saves: the edited shared model goes back through
//! `omni_core::odt`, which patches only the changed paragraphs of the
//! original package. This layer adds the disk-conflict checks.

use crate::file_watch::Revision;
use omni_core::document_text::Document as SharedDocument;
use std::path::Path;

/// Refusal for edits the model patch cannot represent honestly.
const CANNOT_SAVE: &str = "Cannot save this ODT document.";

/// Saves the edited document back to the original `.odt` package atomically:
/// then `save_odt_guarded`, which stages a temp package,
/// verifies it by re-parsing, and renames only on success, so a refused or
/// failing save never damages the original. The loaded revision is checked
/// before the package is read and again right before the rename. Returns
/// the saved document plus its revision so the viewer can swap its reading view
/// onto the saved state.
pub fn save_odt_atomic(
    path: &Path,
    expected: Revision,
    raw: &std::collections::BTreeMap<String, String>,
    draft: &SharedDocument,
) -> Result<(omni_core::odt::OdtDocument, Revision), String> {
    let mut saved_revision = expected;
    let saved = omni_core::odt::save_odt_guarded(path, raw, draft, &mut |staged| {
        expected.check(path).map_err(anyhow::Error::msg)?;
        // The rename keeps the staged file's bytes and mtime.
        if let Some(staged) = staged {
            saved_revision = Revision::read(staged);
        }
        Ok(())
    })
    .map_err(|err| format!("{CANNOT_SAVE} {err}"))?;
    Ok((saved, saved_revision))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use omni_core::document_text::{plain_text, replace_range};
    use std::fs;
    use std::io::Write as _;
    use std::path::PathBuf;

    fn raw(path: &Path) -> std::collections::BTreeMap<String, String> {
        omni_core::odt::raw_parts(&fs::read(path).unwrap())
    }

    /// The document at `path` with its first paragraph's text replaced.
    fn edited(path: &Path, text: &str) -> SharedDocument {
        let mut model = omni_core::odt::read_odt(&fs::read(path).unwrap())
            .unwrap()
            .model;
        let end = plain_text(&model)
            .find("\n\n")
            .unwrap_or(plain_text(&model).len());
        replace_range(&mut model, 0..end, text).unwrap();
        model
    }

    // -- Save ----------------------------------------------------------------

    /// Builds a minimal editable ODT package at `path`.
    pub(crate) fn build_odt(path: &Path, content_body: &str) {
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" office:version="1.2"><office:body><office:text>{content_body}</office:text></office:body></office:document-content>"#
        );
        let file = fs::File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file("mimetype", stored).unwrap();
        writer
            .write_all(omni_core::odt::ODT_MIMETYPE.as_bytes())
            .unwrap();
        writer
            .start_file("content.xml", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content.as_bytes()).unwrap();
        writer.finish().unwrap();
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{label}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        omni_core::file_ops::canonical(&dir).unwrap_or(dir)
    }

    #[test]
    fn save_round_trips_a_text_edit_and_refreshes_the_stamp() {
        let dir = temp_dir("omni-odt-save");
        let path = dir.join("round.odt");
        build_odt(&path, r#"<text:p>before</text:p>"#);
        let stamp = Revision::read(&path);
        let draft = "after";
        let (saved, new_stamp) =
            save_odt_atomic(&path, stamp, &raw(&path), &edited(&path, draft)).unwrap();
        assert_eq!(plain_text(&saved.model), draft);
        assert!(saved.omissions.is_empty());
        assert!(new_stamp.stamp.changed_from(&stamp.stamp));
        // The saved file reads back with the new text.
        let reread = omni_core::odt::read_odt(&fs::read(&path).unwrap())
            .map_err(|e| e.to_string())
            .unwrap();
        assert_eq!(plain_text(&reread.model), draft);
    }

    #[test]
    fn save_refuses_on_conflict_without_touching_the_original() {
        let dir = temp_dir("omni-odt-conflict");
        let path = dir.join("conflict.odt");
        build_odt(&path, r#"<text:p>before</text:p>"#);
        let stale = Revision::read(&dir.join("missing.odt"));
        let original = fs::read(&path).unwrap();
        let err = save_odt_atomic(&path, stale, &raw(&path), &edited(&path, "after")).unwrap_err();
        assert!(err.contains("changed"), "unexpected error: {err}");
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn save_refuses_an_edit_that_lands_while_the_package_is_staged() {
        let dir = temp_dir("omni-odt-late-conflict");
        let path = dir.join("late.odt");
        build_odt(&path, r#"<text:p>before</text:p>"#);
        let model = omni_core::odt::read_odt(&fs::read(&path).unwrap())
            .unwrap()
            .model;
        let expected = Revision::read(&path);
        let err = omni_core::odt::save_odt_guarded(&path, &raw(&path), &model, &mut |staged| {
            if staged.is_some() {
                fs::write(&path, b"someone else").unwrap();
            }
            expected.check(&path).map_err(anyhow::Error::msg)
        })
        .unwrap_err();
        assert!(err.to_string().contains("changed on disk"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), b"someone else");
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "no staged leftovers"
        );
    }

    #[test]
    fn save_refuses_documents_with_features_that_would_drop() {
        let dir = temp_dir("omni-odt-copyonly");
        let path = dir.join("frames.odt");
        build_odt(
            &path,
            r#"<text:p>keep</text:p><draw:frame xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" svg:width="1cm" svg:height="1cm" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:text-box><text:p>framed</text:p></draw:text-box></draw:frame>"#,
        );
        let stamp = Revision::read(&path);
        let original = fs::read(&path).unwrap();
        let err =
            save_odt_atomic(&path, stamp, &raw(&path), &edited(&path, "keep edited")).unwrap_err();
        assert!(err.contains("drop"), "unexpected error: {err}");
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}
