//! Pure, GPUI-free state model for the Explorer Add Folder dialog (#273):
//! contextual target resolution, dialog state transitions, and path
//! validation. The GPUI layer injects the home directory and a path probe
//! so this module stays testable without a window. Dialog state is
//! ephemeral by design: created on open, dropped on submit or cancel,
//! never persisted.

use std::path::{Path, PathBuf};

use crate::path_bar::{PathKind, expand_path};

/// The dialog's header/field label. Strictly "Add folder": "Path" stays
/// reserved exclusively for the separate path-navigation command.
pub const ADD_FOLDER_LABEL: &str = "Add folder";

/// Placeholder shown while the input is empty, illustrating the accepted
/// formats including the tilde shorthand.
pub const ADD_FOLDER_PLACEHOLDER: &str = "/absolute/path or ~/folder";

/// The contextual folder the Add Folder dialog pre-fills: the selected
/// folder itself, the selected file's parent directory, the first active
/// workspace root when nothing is selected, or the home directory when no
/// roots exist.
pub fn resolve_add_folder_target(
    selected: Option<(&Path, bool)>,
    roots: &[PathBuf],
    home: &Path,
) -> PathBuf {
    match selected {
        Some((path, true)) => path.to_owned(),
        Some((path, false)) => path.parent().unwrap_or(home).to_owned(),
        None => roots.first().cloned().unwrap_or_else(|| home.to_owned()),
    }
}

/// Editing state for the Add Folder dialog. `select_all` is set on open so
/// the GPUI layer fully selects the pre-filled path; the first edit clears
/// it, so typing replaces the initial value in one keystroke.
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct AddFolderDialog {
    /// The user's typed text as-is, including invalid or empty drafts.
    pub value: String,
    /// Inline validation error shown directly beneath the input.
    pub error: Option<String>,
    /// Whether the initial value is still wholly selected.
    pub select_all: bool,
}

impl AddFolderDialog {
    /// Open the dialog pre-filled with `initial`, wholly selected and
    /// error-free.
    pub fn open(initial: impl Into<String>) -> Self {
        Self {
            value: initial.into(),
            error: None,
            select_all: true,
        }
    }

    pub fn label(&self) -> &'static str {
        ADD_FOLDER_LABEL
    }

    pub fn placeholder(&self) -> &'static str {
        ADD_FOLDER_PLACEHOLDER
    }

    /// Record an edit: the value changes, any stale inline error clears,
    /// and the initial full selection is released.
    pub fn set_value(&mut self, value: impl Into<String>) {
        self.value = value.into();
        self.error = None;
        self.select_all = false;
    }

    /// Record an invalid submission: the error shows inline and the user's
    /// text stays byte-for-byte unchanged.
    pub fn fail(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
    }

    /// Escape or Cancel: discard the value, any inline error, and the
    /// initial full selection.
    pub fn cancel(&mut self) {
        self.value.clear();
        self.error = None;
        self.select_all = false;
    }
}

/// Outcome of a validated Add Folder submission.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum AddFolderSubmit {
    /// A valid new directory: append its canonical path to the roots.
    Added(PathBuf),
    /// The directory is already a root: expand and refresh it idempotently
    /// without adding a duplicate entry.
    Duplicate(PathBuf),
    /// Invalid input: show the error inline and keep editing.
    Invalid(String),
}

/// Trim, expand `~` / `~/...` against `home`, verify the path is absolute,
/// exists, and is a directory, and canonicalize the result. `roots` decides
/// between [`AddFolderSubmit::Added`] and [`AddFolderSubmit::Duplicate`].
pub fn submit_add_folder(
    input: &str,
    home: &Path,
    roots: &[PathBuf],
    probe: impl Fn(&Path) -> Option<PathKind>,
) -> AddFolderSubmit {
    let value = input.trim();
    if value.is_empty() {
        return AddFolderSubmit::Invalid("Enter a folder path".into());
    }
    let target = expand_path(value, home);
    if !target.is_absolute() {
        return AddFolderSubmit::Invalid("Enter an absolute path or one starting with ~".into());
    }
    match probe(&target) {
        Some(PathKind::Dir) => {
            let canonical = target.canonicalize().unwrap_or(target);
            if roots
                .iter()
                .any(|r| r.canonicalize().ok().as_deref() == Some(canonical.as_path()))
            {
                AddFolderSubmit::Duplicate(canonical)
            } else {
                AddFolderSubmit::Added(canonical)
            }
        }
        Some(PathKind::File) => {
            AddFolderSubmit::Invalid(format!("“{}” is not a folder", target.display()))
        }
        None => AddFolderSubmit::Invalid(format!("No folder exists at “{}”", target.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn home() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omni-add-folder-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn probe(p: &Path) -> Option<PathKind> {
        if p.is_dir() {
            Some(PathKind::Dir)
        } else if p.exists() {
            Some(PathKind::File)
        } else {
            None
        }
    }

    // Contextual target resolution.

    #[test]
    fn target_prefers_the_selected_folder_itself() {
        let h = home();
        let dir = h.join("picked");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            resolve_add_folder_target(Some((dir.as_path(), true)), &[h.clone()], &h),
            dir
        );
    }

    #[test]
    fn target_uses_a_selected_files_parent() {
        let h = home();
        let parent = h.join("parent");
        fs::create_dir_all(&parent).unwrap();
        let file = parent.join("file.txt");
        fs::write(&file, "x").unwrap();
        assert_eq!(
            resolve_add_folder_target(Some((file.as_path(), false)), &[h.clone()], &h),
            parent
        );
    }

    #[test]
    fn target_falls_to_first_root_without_selection() {
        let h = home();
        let root = h.join("root");
        fs::create_dir_all(&root).unwrap();
        assert_eq!(
            resolve_add_folder_target(None, &[root.clone(), h.clone()], &h),
            root
        );
    }

    #[test]
    fn target_falls_to_home_with_no_roots_and_no_selection() {
        let h = home();
        assert_eq!(resolve_add_folder_target(None, &[], &h), h);
    }

    // Dialog state transitions.

    #[test]
    fn open_prefills_selects_all_and_has_no_error() {
        let d = AddFolderDialog::open("/tmp/x");
        assert_eq!(d.value, "/tmp/x");
        assert!(d.select_all);
        assert_eq!(d.error, None);
        assert_eq!(d.label(), "Add folder");
        assert_eq!(d.placeholder(), "/absolute/path or ~/folder");
    }

    #[test]
    fn editing_clears_error_and_releases_selection() {
        let mut d = AddFolderDialog::open("/tmp/x");
        d.fail("No folder exists");
        d.set_value("/tmp/y");
        assert_eq!(d.value, "/tmp/y");
        assert_eq!(d.error, None);
        assert!(!d.select_all);
    }

    #[test]
    fn invalid_submit_keeps_text_intact() {
        let mut d = AddFolderDialog::open("~/gone");
        d.fail("No folder exists at “~/gone”");
        assert_eq!(d.value, "~/gone");
        assert!(d.error.is_some());
    }

    #[test]
    fn cancel_discards_value_and_error() {
        let mut d = AddFolderDialog::open("/tmp/x");
        d.fail("bad");
        d.cancel();
        assert_eq!(d, AddFolderDialog::default());
    }

    // Path validation.

    #[test]
    fn valid_directory_is_added_canonicalized() {
        let h = home();
        let dir = h.join("new");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            submit_add_folder(&format!("{}/", dir.display()), &h, &[], probe),
            AddFolderSubmit::Added(dir)
        );
    }

    #[test]
    fn tilde_shorthand_expands_against_home() {
        let h = home();
        fs::create_dir_all(h.join("docs")).unwrap();
        assert_eq!(
            submit_add_folder("~/docs", &h, &[], probe),
            AddFolderSubmit::Added(h.join("docs"))
        );
    }

    #[test]
    fn bare_tilde_is_home() {
        let h = home();
        assert_eq!(
            submit_add_folder("  ~  ", &h, &[], probe),
            AddFolderSubmit::Added(h)
        );
    }

    #[test]
    fn whitespace_is_trimmed() {
        let h = home();
        fs::create_dir_all(h.join("sp")).unwrap();
        assert_eq!(
            submit_add_folder(&format!("  {}  ", h.join("sp").display()), &h, &[], probe),
            AddFolderSubmit::Added(h.join("sp"))
        );
    }

    #[test]
    fn existing_root_is_a_duplicate() {
        let h = home();
        let root = h.join("root");
        fs::create_dir_all(&root).unwrap();
        assert_eq!(
            submit_add_folder(&root.display().to_string(), &h, &[root.clone()], probe),
            AddFolderSubmit::Duplicate(root)
        );
    }

    #[test]
    fn empty_input_is_invalid() {
        let h = home();
        assert_eq!(
            submit_add_folder("   ", &h, &[], probe),
            AddFolderSubmit::Invalid("Enter a folder path".into())
        );
    }

    #[test]
    fn relative_path_is_invalid() {
        let h = home();
        assert!(matches!(
            submit_add_folder("relative/path", &h, &[], probe),
            AddFolderSubmit::Invalid(_)
        ));
    }

    #[test]
    fn nonexistent_path_is_invalid() {
        let h = home();
        let gone = h.join("gone");
        assert_eq!(
            submit_add_folder(&gone.display().to_string(), &h, &[], probe),
            AddFolderSubmit::Invalid(format!("No folder exists at “{}”", gone.display()))
        );
    }

    #[test]
    fn regular_file_is_invalid() {
        let h = home();
        let file = h.join("file.txt");
        fs::write(&file, "x").unwrap();
        assert!(matches!(
            submit_add_folder(&file.display().to_string(), &h, &[], probe),
            AddFolderSubmit::Invalid(_)
        ));
    }
}
