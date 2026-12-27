//! In-place RTF saves: the edited shared model goes back through
//! `omni_core::rtf`, which regenerates the document, verifies the staged
//! bytes by reparsing them, and leaves semantically unchanged files
//! byte-untouched. This layer adds the disk-conflict checks.

use crate::file_watch::Revision;
use omni_core::document_text::Document as SharedDocument;
use std::path::Path;

/// Refusal for edits the guarded save cannot publish honestly.
const CANNOT_SAVE: &str = "Cannot save this RTF document.";

/// Saves the edited document back to the original `.rtf` file atomically
/// through `save_rtf_guarded`: the loaded revision is checked before the
/// file is read and again right before the verified stage is renamed into
/// place, so a refused or failing save never damages the original. Returns
/// the saved document plus its revision so the viewer can swap its reading
/// view onto the saved state.
pub fn save_rtf_atomic(
    path: &Path,
    expected: Revision,
    draft: &SharedDocument,
) -> Result<(omni_core::rtf::RtfDocument, Revision), String> {
    let mut saved_revision = expected;
    let saved = omni_core::rtf::save_rtf_guarded(path, draft, &mut |staged| {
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
    use omni_core::document_text::{SaveVerdict, plain_text, replace_range};
    use omni_core::rtf::save_verdict;
    use std::fs;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("{label}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        omni_core::file_ops::canonical(&dir).unwrap_or(dir)
    }

    fn read_model(path: &Path) -> SharedDocument {
        omni_core::rtf::read_rtf(&fs::read(path).unwrap())
            .map_err(|e| e.to_string())
            .unwrap()
            .model
    }

    /// The document at `path` with its first paragraph's text replaced.
    fn edited(path: &Path, text: &str) -> SharedDocument {
        let mut model = read_model(path);
        let plain = plain_text(&model);
        let end = plain.find("\n\n").unwrap_or(plain.len());
        replace_range(&mut model, 0..end, text).unwrap();
        model
    }

    // -- Save ---------------------------------------------------------------

    #[test]
    fn save_round_trips_a_text_edit_and_refreshes_the_stamp() {
        let dir = temp_dir("omni-rtf-save");
        let path = dir.join("round.rtf");
        fs::write(&path, br"{\rtf1\ansi before\par}").unwrap();
        let stamp = Revision::read(&path);
        let draft = "after";
        let (saved, new_stamp) = save_rtf_atomic(&path, stamp, &edited(&path, draft)).unwrap();
        assert_eq!(plain_text(&saved.model), draft);
        assert_eq!(save_verdict(&saved), SaveVerdict::Editable);
        assert!(new_stamp.stamp.changed_from(&stamp.stamp));
        // The saved file reads back with the new text.
        assert_eq!(plain_text(&read_model(&path)), draft);
    }

    #[test]
    fn save_refuses_on_conflict_without_touching_the_original() {
        let dir = temp_dir("omni-rtf-conflict");
        let path = dir.join("conflict.rtf");
        fs::write(&path, br"{\rtf1\ansi before\par}").unwrap();
        let stale = Revision::read(&dir.join("missing.rtf"));
        let original = fs::read(&path).unwrap();
        let err = save_rtf_atomic(&path, stale, &edited(&path, "after")).unwrap_err();
        assert!(err.contains("changed"), "unexpected error: {err}");
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn save_refuses_an_edit_that_lands_while_the_stage_is_verified() {
        let dir = temp_dir("omni-rtf-late-conflict");
        let path = dir.join("late.rtf");
        fs::write(&path, br"{\rtf1\ansi before\par}").unwrap();
        let model = edited(&path, "after");
        let expected = Revision::read(&path);
        let err = omni_core::rtf::save_rtf_guarded(&path, &model, &mut |staged| {
            if staged.is_some() {
                fs::write(&path, b"someone else").unwrap();
            }
            expected.check(&path).map_err(anyhow::Error::msg)
        })
        .unwrap_err();
        assert!(err.to_string().contains("changed on disk"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), b"someone else");
        assert_eq!(dir.read_dir().unwrap().count(), 1, "no staged leftovers");
    }

    #[test]
    fn save_refuses_documents_with_features_that_would_drop() {
        let dir = temp_dir("omni-rtf-copyonly");
        let path = dir.join("pictures.rtf");
        fs::write(&path, br"{\rtf1 keep{\pict\wmetafile8 0102}}").unwrap();
        let stamp = Revision::read(&path);
        let original = fs::read(&path).unwrap();
        let err = save_rtf_atomic(&path, stamp, &edited(&path, "keep edited")).unwrap_err();
        assert!(err.contains("drop"), "unexpected error: {err}");
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn semantically_unchanged_drafts_leave_the_file_byte_untouched() {
        let dir = temp_dir("omni-rtf-untouched");
        let path = dir.join("kept.rtf");
        let bytes = br"{\rtf1\ansi\deff0 My own header. before\par}";
        fs::write(&path, bytes).unwrap();
        let stamp = Revision::read(&path);
        // Splitting one run into two changes nothing semantically.
        let mut draft = read_model(&path);
        let runs = draft.blocks[0].runs_mut().unwrap();
        let whole = runs[0].as_text().to_owned();
        let (head, tail) = whole.split_at(whole.len() - 2);
        *runs = vec![
            omni_core::document_text::Run::plain(head),
            omni_core::document_text::Run::plain(tail),
        ];
        let (_, stamp_after) = save_rtf_atomic(&path, stamp, &draft).unwrap();
        assert!(!stamp_after.stamp.changed_from(&stamp.stamp));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}
