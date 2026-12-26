//! Rename validation, inline-edit state transitions and the field's initial
//! selection, shared by the file explorer, active tab title pencil (#201), and inspector pencil (#202).

use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RenameValidation {
    Valid(String),
    Unchanged,
    Invalid(&'static str),
}

/// Validate a proposed single-component file or folder name before touching
/// the file system.
pub(crate) fn validate_rename(current: &str, candidate: &str) -> RenameValidation {
    if candidate.is_empty() {
        return RenameValidation::Invalid("Name cannot be empty");
    }
    if candidate.trim() != candidate {
        return RenameValidation::Invalid("Name cannot start or end with whitespace");
    }
    if candidate == "." || candidate == ".." {
        return RenameValidation::Invalid("Enter a valid file or folder name");
    }
    if candidate.contains('/') || candidate.contains('\\') {
        return RenameValidation::Invalid("Name cannot contain path separators");
    }
    if candidate == current {
        return RenameValidation::Unchanged;
    }
    RenameValidation::Valid(candidate.to_owned())
}

/// Select the stem of a file with a non-empty extension, using the last dot.
/// Folders and names without an extension keep the full-name selection.
pub(crate) fn rename_preselect(name: &str, is_dir: bool) -> Option<Range<usize>> {
    if is_dir {
        return None;
    }
    let path = Path::new(name);
    let ext = path.extension()?;
    if ext.is_empty() {
        return None;
    }
    Some(0..path.file_stem()?.len())
}

/// Preselect what typing should replace in a rename field that holds `name`.
/// Set on the input itself: ⌘A sent as a keystroke is an app command that runs
/// after the keys queued behind it.
pub(crate) fn select_stem(
    input: &mut gpui_component::input::InputState,
    name: &str,
    is_dir: bool,
    cx: &mut gpui::Context<gpui_component::input::InputState>,
) {
    let stem = rename_preselect(name, is_dir).unwrap_or(0..name.len());
    input.set_selected_range(stem, cx);
}

/// Check for an existing sibling file, folder, or symlink before issuing the
/// atomic no-clobber move syscall.
pub(crate) fn check_collision(parent: &Path, new_name: &str) -> Result<PathBuf, String> {
    let dest = parent.join(new_name);
    if std::fs::symlink_metadata(&dest).is_ok() {
        return Err(format!("\"{new_name}\" already exists"));
    }
    Ok(dest)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InlineEditEvent {
    Open,
    CommitEnter,
    CommitBlur,
    CancelEsc,
    #[allow(dead_code)]
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InlineEditOutcome {
    Editing,
    Submit,
    CloseRevert,
    CloseRevertReport,
}

/// Shared inline-edit transition rules across explorer, tab title, and inspector.
pub(crate) fn inline_edit_transition(event: InlineEditEvent) -> InlineEditOutcome {
    match event {
        InlineEditEvent::Open => InlineEditOutcome::Editing,
        InlineEditEvent::CommitEnter | InlineEditEvent::CommitBlur => InlineEditOutcome::Submit,
        InlineEditEvent::CancelEsc => InlineEditOutcome::CloseRevert,
        InlineEditEvent::Failed => InlineEditOutcome::CloseRevertReport,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rename_rejects_invalid_and_detects_unchanged() {
        assert_eq!(
            validate_rename("a.txt", ""),
            RenameValidation::Invalid("Name cannot be empty")
        );
        assert_eq!(
            validate_rename("a.txt", " a.txt"),
            RenameValidation::Invalid("Name cannot start or end with whitespace")
        );
        assert_eq!(
            validate_rename("a.txt", "a.txt "),
            RenameValidation::Invalid("Name cannot start or end with whitespace")
        );
        assert_eq!(
            validate_rename("a.txt", "."),
            RenameValidation::Invalid("Enter a valid file or folder name")
        );
        assert_eq!(
            validate_rename("a.txt", ".."),
            RenameValidation::Invalid("Enter a valid file or folder name")
        );
        assert_eq!(
            validate_rename("a.txt", "sub/a.txt"),
            RenameValidation::Invalid("Name cannot contain path separators")
        );
        assert_eq!(
            validate_rename("a.txt", "sub\\a.txt"),
            RenameValidation::Invalid("Name cannot contain path separators")
        );
        assert_eq!(
            validate_rename("a.txt", "a.txt"),
            RenameValidation::Unchanged
        );
        assert_eq!(
            validate_rename("a.txt", "b.txt"),
            RenameValidation::Valid("b.txt".into())
        );
    }

    #[test]
    fn check_collision_rejects_existing_sibling_and_accepts_free_name() {
        let dir = std::env::temp_dir().join(format!(
            "omni-rename-collision-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("taken.txt"), "x").unwrap();

        let err = check_collision(&dir, "taken.txt").unwrap_err();
        assert!(err.contains("taken.txt"), "unexpected message: {err}");
        assert_eq!(
            check_collision(&dir, "free.txt").unwrap(),
            dir.join("free.txt")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_preselect_returns_stem_range_only_for_extensions() {
        // Rust `Path` last-dot semantics: the final dot splits stem and
        // extension, so multi-dot names keep everything before the last dot.
        assert_eq!(rename_preselect("report.final.pdf", false), Some(0..12));
        assert_eq!(rename_preselect("archive.tar.gz", false), Some(0..11));
        assert_eq!(rename_preselect("note.txt", false), Some(0..4));

        assert_eq!(rename_preselect("project.v2", true), None);
        assert_eq!(rename_preselect("project.v2", false), Some(0..7));
        assert_eq!(rename_preselect("Makefile", false), None);
        assert_eq!(rename_preselect(".env", false), None);
        assert_eq!(rename_preselect(".env.local", false), Some(0..4));
        assert_eq!(rename_preselect("notes.", false), None);
        assert_eq!(rename_preselect("Documents", true), None);

        // The range is in bytes, including for Unicode stems.
        assert_eq!(rename_preselect("日本語.txt", false), Some(0..9));
    }

    #[test]
    fn inline_edit_transitions_match_shared_semantics() {
        assert_eq!(
            inline_edit_transition(InlineEditEvent::Open),
            InlineEditOutcome::Editing
        );
        assert_eq!(
            inline_edit_transition(InlineEditEvent::CommitEnter),
            InlineEditOutcome::Submit
        );
        assert_eq!(
            inline_edit_transition(InlineEditEvent::CommitBlur),
            InlineEditOutcome::Submit
        );
        assert_eq!(
            inline_edit_transition(InlineEditEvent::CancelEsc),
            InlineEditOutcome::CloseRevert
        );
        assert_eq!(
            inline_edit_transition(InlineEditEvent::Failed),
            InlineEditOutcome::CloseRevertReport
        );
    }
}
