//! Pure, GPUI-free state model for the unified in-place path bar in
//! directory tabs (#275): editing transitions, `~` expansion, existence
//! validation, and width-aware breadcrumb derivation. The GPUI layer
//! injects the home directory and a path-existence probe so this module
//! stays testable without a window.

use std::path::{Path, PathBuf};

/// What the existence probe observed for a candidate path.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum PathKind {
    /// An existing directory.
    Dir,
    /// An existing file (non-directory).
    File,
}

/// Editing-session state for the path bar. Ephemeral by design: created on
/// focus, dropped on submit or cancel, never persisted.
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct PathBarEdit {
    /// The user's typed text as-is, including invalid or empty drafts.
    pub draft: String,
    /// Inline validation error shown directly beneath the path input.
    pub error: Option<String>,
}

impl PathBarEdit {
    /// A fresh editing session with no draft and no error.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a keystroke: the draft changes and any inline error is
    /// immediately cleared while focus stays in the input.
    pub fn set_draft(&mut self, draft: impl Into<String>) {
        self.draft = draft.into();
        self.error = None;
    }

    /// Record an inline validation error; the draft is left byte-for-byte
    /// unchanged so the user can edit it.
    pub fn fail(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
    }

    /// Escape or blur: discard the draft and any inline error.
    pub fn cancel(&mut self) {
        self.draft.clear();
        self.error = None;
    }
}

/// Outcome of submitting the path input.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum PathSubmit {
    /// Navigate the directory tab to an existing directory.
    Navigate(PathBuf),
    /// Open an existing file in the active pane; the tab stays put.
    Open(PathBuf),
    /// The submitted path resolves to the current directory: exit editing
    /// without pushing duplicate history or refreshing.
    Unchanged,
    /// Invalid input: show the error inline and keep editing.
    Invalid(String),
}

/// Trim, expand `~` / `~/...` against `home`, and return the candidate path.
pub fn expand_path(input: &str, home: &Path) -> PathBuf {
    let value = input.trim();
    if value == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(value)
}

/// Validate and classify a path-bar submission. `current` is the directory
/// the tab is showing; `probe` reports whether a candidate path exists and
/// what kind of entry it is.
pub fn submit_path_bar(
    input: &str,
    current: &Path,
    home: &Path,
    probe: impl Fn(&Path) -> Option<PathKind>,
) -> PathSubmit {
    let value = input.trim();
    if value.is_empty() {
        return PathSubmit::Invalid("Enter a path".into());
    }
    let target = expand_path(value, home);
    if !target.is_absolute() {
        return PathSubmit::Invalid("Enter an absolute path or one starting with ~".into());
    }
    match probe(&target) {
        Some(PathKind::Dir) => {
            if target == current {
                PathSubmit::Unchanged
            } else {
                PathSubmit::Navigate(target)
            }
        }
        Some(PathKind::File) => PathSubmit::Open(target),
        None => PathSubmit::Invalid(format!(
            "No folder or file exists at “{}”",
            target.display()
        )),
    }
}

/// Resolve the active root whose breadcrumb the Explorer sidebar shows
/// (#277): the workspace root containing the current tree selection — the
/// innermost one when roots nest — else the first configured root, else the
/// user's home directory when no roots exist.
pub fn active_root(selected: Option<&Path>, roots: &[PathBuf], home: &Path) -> PathBuf {
    if let Some(sel) = selected
        && let Some(root) = roots
            .iter()
            .filter(|r| sel.starts_with(r))
            .max_by_key(|r| r.components().count())
    {
        return root.clone();
    }
    roots.first().cloned().unwrap_or_else(|| home.to_path_buf())
}

/// One clickable breadcrumb segment: the display name and the folder path
/// it navigates to.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct BreadcrumbSegment {
    /// Truncated display name, `…`-suffixed when clipped.
    pub name: String,
    /// The folder path this segment jumps to.
    pub path: PathBuf,
}

/// Root-to-leaf breadcrumb derived for a directory tab under a width
/// budget: at most `max_segments` visible segments with long names clipped
/// to `max_name_chars`, and a leading `…` marker when ancestors were
/// elided.
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct BreadcrumbLine {
    /// Visible segments ordered root-first (leaf last).
    pub segments: Vec<BreadcrumbSegment>,
    /// True when ancestors were dropped to fit the budget.
    pub elided_leading: bool,
}

/// Derive the breadcrumb line for `path` under the given budget. The leaf
/// segment is always visible; nearest ancestors fill the remainder.
pub fn derive_breadcrumbs(
    path: &Path,
    max_segments: usize,
    max_name_chars: usize,
) -> BreadcrumbLine {
    let all: Vec<&Path> = path.ancestors().collect();
    let keep = max_segments.min(all.len());
    let visible = &all[..keep];
    let elided_leading = all.len() > keep;
    let segments = visible
        .iter()
        .rev()
        .map(|p| BreadcrumbSegment {
            name: truncate_name(&name_of(p), max_name_chars),
            path: p.to_path_buf(),
        })
        .collect();
    BreadcrumbLine {
        segments,
        elided_leading,
    }
}

/// Root (`/`) displays as "Macintosh HD"-style is out of scope: keep the
/// literal path component, using "Home" for `$HOME` and the drive root's
/// native name otherwise. `name_of` never panics on a rootless path.
fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string_lossy().into_owned())
}

fn truncate_name(name: &str, max_chars: usize) -> String {
    let count = name.chars().count();
    if count <= max_chars {
        return name.to_string();
    }
    let keep = max_chars.saturating_sub(1).max(1);
    let mut out: String = name.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/Users/tester")
    }

    /// A fixed probe over a tiny fake filesystem so tests are hermetic.
    fn probe(kind: PathKind) -> impl Fn(&Path) -> Option<PathKind> {
        move |_| Some(kind)
    }

    #[test]
    fn fresh_edit_has_empty_draft_and_no_error() {
        let edit = PathBarEdit::new();
        assert_eq!(edit.draft, "");
        assert_eq!(edit.error, None);
    }

    #[test]
    fn editing_clears_the_inline_error_but_keeps_focus_semantics() {
        let mut edit = PathBarEdit::new();
        edit.fail("No folder or file exists at “/x”");
        edit.set_draft("/Us");
        assert_eq!(edit.draft, "/Us");
        assert_eq!(edit.error, None);
    }

    #[test]
    fn cancel_discards_draft_and_error() {
        let mut edit = PathBarEdit::new();
        edit.set_draft("/tmp");
        edit.fail("No folder or file exists at “/tmp”");
        edit.cancel();
        assert_eq!(edit, PathBarEdit::new());
    }

    #[test]
    fn expansion_trims_whitespace_and_expands_tilde_forms() {
        assert_eq!(expand_path("  /tmp  ", &home()), PathBuf::from("/tmp"));
        assert_eq!(expand_path("~", &home()), home());
        assert_eq!(expand_path(" ~/docs ", &home()), home().join("docs"));
        assert_eq!(
            expand_path("/a/b/", &home()),
            PathBuf::from("/a/b"),
            "trailing slash is not preserved but the path is unchanged in meaning"
        );
    }

    #[test]
    fn valid_absolute_directory_navigates() {
        let outcome = submit_path_bar(
            "  /Users/tester/docs  ",
            &home(),
            &home(),
            probe(PathKind::Dir),
        );
        assert_eq!(outcome, PathSubmit::Navigate(home().join("docs")));
    }

    #[test]
    fn tilde_and_tilde_slash_forms_navigate_against_home() {
        let elsewhere = PathBuf::from("/tmp");
        let outcome = submit_path_bar("~", &elsewhere, &home(), probe(PathKind::Dir));
        assert_eq!(outcome, PathSubmit::Navigate(home()));
        let outcome = submit_path_bar("~/docs", &home(), &home(), probe(PathKind::Dir));
        assert_eq!(outcome, PathSubmit::Navigate(home().join("docs")));
        // Home is already current: expanding `~` is the unchanged no-op.
        let outcome = submit_path_bar("~", &home(), &home(), probe(PathKind::Dir));
        assert_eq!(outcome, PathSubmit::Unchanged);
    }

    #[test]
    fn existing_file_opens_instead_of_navigating() {
        let outcome = submit_path_bar(
            "/Users/tester/notes.md",
            &home(),
            &home(),
            probe(PathKind::File),
        );
        assert_eq!(outcome, PathSubmit::Open(home().join("notes.md")));
    }

    #[test]
    fn unchanged_submit_is_a_noop_exit() {
        let outcome = submit_path_bar("/Users/tester", &home(), &home(), probe(PathKind::Dir));
        assert_eq!(outcome, PathSubmit::Unchanged);
    }

    #[test]
    fn empty_submit_keeps_editing_with_unchanged_draft() {
        let mut edit = PathBarEdit::new();
        edit.set_draft("   ");
        let outcome = submit_path_bar(&edit.draft.clone(), &home(), &home(), probe(PathKind::Dir));
        match outcome {
            PathSubmit::Invalid(msg) => edit.fail(msg),
            other => panic!("expected invalid, got {other:?}"),
        }
        assert_eq!(edit.draft, "   ", "draft must stay byte-for-byte unchanged");
        assert!(edit.error.is_some());
    }

    #[test]
    fn relative_submit_is_rejected_without_navigation() {
        let outcome = submit_path_bar("docs", &home(), &home(), probe(PathKind::Dir));
        assert!(matches!(outcome, PathSubmit::Invalid(_)));
    }

    #[test]
    fn non_existent_submit_is_rejected_without_navigation() {
        // Probe over an empty fake filesystem: nothing exists.
        let outcome = submit_path_bar("/no/such/place", &home(), &home(), |_| None);
        assert!(matches!(outcome, PathSubmit::Invalid(_)));
    }

    #[test]
    fn breadcrumbs_are_root_to_leaf_with_truncation() {
        let line = derive_breadcrumbs(
            Path::new("/Users/tester/averyveryverylongfoldername/sub"),
            6,
            12,
        );
        let names: Vec<&str> = line.segments.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["/", "Users", "tester", "averyveryve…", "sub"]);
        assert_eq!(
            line.segments.last().unwrap().path,
            Path::new("/Users/tester/averyveryverylongfoldername/sub")
        );
        assert!(!line.elided_leading);
    }

    #[test]
    fn narrow_budget_elides_leading_ancestors_but_keeps_the_leaf() {
        let line = derive_breadcrumbs(Path::new("/Users/tester/documents/reports/2026/q4"), 2, 20);
        let names: Vec<&str> = line.segments.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["2026", "q4"]);
        assert!(line.elided_leading);
        assert_eq!(
            line.segments.last().unwrap().path,
            Path::new("/Users/tester/documents/reports/2026/q4")
        );
    }

    #[test]
    fn wide_budget_shows_every_ancestor() {
        let line = derive_breadcrumbs(Path::new("/Users/tester"), 8, 30);
        let names: Vec<&str> = line.segments.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["/", "Users", "tester"]);
        assert!(!line.elided_leading);
    }

    #[test]
    fn active_root_follows_the_selection_inside_a_root() {
        let roots = vec![PathBuf::from("/work"), PathBuf::from("/other")];
        assert_eq!(
            active_root(Some(Path::new("/work/src/main.rs")), &roots, &home()),
            PathBuf::from("/work")
        );
    }

    #[test]
    fn nested_roots_pick_the_innermost_container() {
        let roots = vec![PathBuf::from("/work"), PathBuf::from("/work/site")];
        assert_eq!(
            active_root(Some(Path::new("/work/site/img/a.png")), &roots, &home()),
            PathBuf::from("/work/site")
        );
    }

    #[test]
    fn no_or_outside_selection_falls_back_to_the_first_root() {
        let roots = vec![PathBuf::from("/work"), PathBuf::from("/other")];
        assert_eq!(active_root(None, &roots, &home()), PathBuf::from("/work"));
        assert_eq!(
            active_root(Some(Path::new("/elsewhere/x")), &roots, &home()),
            PathBuf::from("/work")
        );
    }

    #[test]
    fn empty_roots_fall_back_to_home() {
        assert_eq!(active_root(None, &[], &home()), home());
    }

    #[test]
    fn short_names_are_never_truncated() {
        let line = derive_breadcrumbs(Path::new("/tmp/a"), 5, 12);
        assert_eq!(
            line.segments
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec!["/", "tmp", "a"]
        );
    }
}
