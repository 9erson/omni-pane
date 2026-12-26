//! GPUI-free git status badges for the explorer: given the browsed roots,
//! resolve each root's owning work tree, run the read-only NUL-delimited
//! porcelain v1 status query once per work tree, and map absolute file
//! paths to exactly one of two badges — [`Badge::Modified`] or
//! [`Badge::Untracked`]. Untracked files report individually (never
//! collapsed into directories); deletions produce no badge.
//!
//! The only subprocess invocation here is the single read-only status query
//! (`status --porcelain=v1 -z`) per work tree — never any VCS write — and
//! every failure mode (missing git, a root outside any work tree, a failing
//! query) degrades silently to no statuses. The owning work tree is resolved
//! by walking ancestors for a `.git` entry, so a refresh spawns one process,
//! not two. Results are memoized per work tree behind a stat key of the
//! repository's `.git/index` and `.git/HEAD` plus a short freshness window,
//! so back-to-back refreshes (expand, focus, watcher ticks) cost no
//! subprocess at all while external work-tree edits still surface within
//! [`CACHE_FRESHNESS`]. The module imports nothing from the UI layer; callers
//! spawn [`badges_for_roots`] as background work so nothing blocks.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::Metadata;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The badge a file carries in the explorer tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    /// Any tracked change, staged or unstaged, including renames and copies.
    Modified,
    /// Present in the work tree but not tracked.
    Untracked,
}

/// #518: Detailed per-file git state for the Inspector's Git status row,
/// parsed from the XY porcelain v1 status codes already queried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileGitState {
    Staged,
    Unstaged,
    Both,
    Untracked,
    Clean,
}

impl FileGitState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Staged => "Staged",
            Self::Unstaged => "Unstaged",
            Self::Both => "Staged & unstaged",
            Self::Untracked => "Untracked",
            Self::Clean => "Clean",
        }
    }
}

/// #518: Inspector git status snapshot for one path inside a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InspectorGitInfo {
    pub(crate) branch: String,
    pub(crate) state: FileGitState,
}

/// #518: Query branch and per-file git state for `path` using the same
/// read-only subprocess discipline (one `status --porcelain=v1 -z
/// --untracked-files=all --branch` call, work tree resolved without git).
/// Returns `None` outside repositories or when git is unavailable.
pub(crate) fn inspector_git_status(path: &Path) -> Option<InspectorGitInfo> {
    let dir = if path.is_dir() { path } else { path.parent()? };
    let work_tree = work_tree_of(dir)?;
    let output = status_query(&work_tree)?;
    let (branch, states, _) = parse_porcelain_detailed(&output, &work_tree);
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let state = states
        .get(&canon)
        .or_else(|| states.get(path))
        .copied()
        .unwrap_or(FileGitState::Clean);
    Some(InspectorGitInfo {
        branch: branch.unwrap_or_else(|| "HEAD".to_owned()),
        state,
    })
}

/// How long a memoized status stays fresh before the work tree is re-queried
/// even when `.git/index` and `.git/HEAD` look untouched. Bounds the
/// staleness window for work-tree edits that no repository metadata records.
const CACHE_FRESHNESS: Duration = Duration::from_millis(900);

/// One memoized status result and the repository stat that produced it.
struct CachedStatus {
    /// `(mtime, len)` of `.git/index`, then `.git/HEAD`.
    key: Option<(Metadata, Metadata)>,
    read_at: Instant,
    branch: Option<String>,
    badges: HashMap<PathBuf, Badge>,
    states: HashMap<PathBuf, FileGitState>,
}

/// Process-wide per-work-tree status memo. Git status results are pure reads
/// of repository state, so a stat-keyed cache keyed by canonical work tree is
/// safe to share across roots and repositories.
static STATUS_CACHE: Mutex<Option<HashMap<PathBuf, CachedStatus>>> = Mutex::new(None);

/// Stat identity of a repository's index and HEAD: the pair that changes on
/// every staging, commit or checkout, so a refresh after any of those
/// re-queries instead of reusing the memo.
fn repo_key(work_tree: &Path) -> Option<(Metadata, Metadata)> {
    let meta = |p: PathBuf| std::fs::metadata(p).ok();
    Some((
        meta(work_tree.join(".git/index"))?,
        meta(work_tree.join(".git/HEAD"))?,
    ))
}

fn same_key(a: &Option<(Metadata, Metadata)>, b: &Option<(Metadata, Metadata)>) -> bool {
    match (a, b) {
        (Some((ai, ah)), Some((bi, bh))) => {
            (ai.modified().ok(), ai.len()) == (bi.modified().ok(), bi.len())
                && (ah.modified().ok(), ah.len()) == (bh.modified().ok(), bh.len())
        }
        (None, None) => true,
        _ => false,
    }
}

/// The cached status for `work_tree`, re-queried when the repository stat
/// moved or the freshness window elapsed. `None` propagates a failed query.
fn cached_status(
    work_tree: &Path,
) -> Option<(
    Option<String>,
    HashMap<PathBuf, FileGitState>,
    HashMap<PathBuf, Badge>,
)> {
    let key = repo_key(work_tree);
    if let Ok(guard) = STATUS_CACHE.lock()
        && let Some(map) = guard.as_ref()
        && let Some(cached) = map.get(work_tree)
        && cached.read_at.elapsed() < CACHE_FRESHNESS
        && same_key(&cached.key, &key)
    {
        return Some((
            cached.branch.clone(),
            cached.states.clone(),
            cached.badges.clone(),
        ));
    }
    let output = status_query(work_tree)?;
    let (branch, states, badges) = parse_porcelain_detailed(&output, work_tree);
    if let Ok(mut guard) = STATUS_CACHE.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert(
            work_tree.to_path_buf(),
            CachedStatus {
                key,
                read_at: Instant::now(),
                branch: branch.clone(),
                badges: badges.clone(),
                states: states.clone(),
            },
        );
    }
    Some((branch, states, badges))
}

/// The repository files whose changes re-token badges: each distinct work
/// tree's index (staging, commits) and HEAD reference (checkouts, branch
/// switches). Roots outside any work tree contribute nothing.
pub fn watch_paths_for_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for root in roots {
        let Some(tree) = work_tree_of(root) else {
            continue;
        };
        if seen.contains(&tree) {
            continue;
        }
        seen.push(tree.clone());
        out.push(tree.join(".git/index"));
        out.push(tree.join(".git/HEAD"));
    }
    out
}

/// Map absolute file paths to badges for the browsed roots. Roots sharing
/// a work tree share one status result — a repository is queried once no
/// matter how many roots point into it, and a fresh-enough result whose
/// repository stat has not moved is reused without spawning git.
/// `None` means a found work tree's query failed — no fresh result exists
/// and the caller keeps whatever it rendered before.
pub fn badges_for_roots(roots: &[PathBuf]) -> Option<HashMap<PathBuf, Badge>> {
    let mut badges = HashMap::new();
    let mut queried_trees: Vec<PathBuf> = Vec::new();
    let mut any_query_failed = false;
    for root in roots {
        let Some(work_tree) = work_tree_of(root) else {
            continue;
        };
        if queried_trees.contains(&work_tree) {
            continue;
        }
        queried_trees.push(work_tree.clone());
        match cached_status(&work_tree) {
            Some((_, _, tree_badges)) => badges.extend(tree_badges),
            None => any_query_failed = true,
        }
    }
    if any_query_failed { None } else { Some(badges) }
}

/// The work tree owning `root`, or `None` when the root does not exist or
/// sits outside any work tree. Resolved without a subprocess: the nearest
/// ancestor holding a `.git` entry (a repository directory, or a `.git` file
/// pointing a linked work tree or submodule at its store) is the work tree.
/// Bare repositories carry no `.git` entry under any ancestor of a browsed
/// path, so they degrade to `None` exactly like `rev-parse --show-toplevel`
/// did. The found directory is canonicalized so reported paths match the
/// resolved spellings git itself used to emit.
fn work_tree_of(root: &Path) -> Option<PathBuf> {
    let mut dir = Some(root);
    while let Some(candidate) = dir {
        if candidate.join(".git").symlink_metadata().is_ok() {
            // Outside any work tree the ancestor walk reaches `/` without a
            // hit; canonicalization also filters a vanished root.
            return candidate.canonicalize().ok();
        }
        dir = candidate.parent();
    }
    None
}

/// The NUL-delimited porcelain v1 status bytes for `work_tree`, with
/// untracked files reported individually and the branch header included.
fn status_query(work_tree: &Path) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(work_tree)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--branch",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

/// Parse the `## <branch>` header emitted by `git status --porcelain=v1 -z --branch`.
fn parse_branch_header(entry: &[u8]) -> Option<String> {
    let rest = entry.strip_prefix(b"## ")?;
    let text = String::from_utf8_lossy(rest);
    let text = text
        .strip_prefix("No commits yet on ")
        .or_else(|| text.strip_prefix("Initial commit on "))
        .unwrap_or(&text);
    let branch = text.split("...").next().unwrap_or(text).trim();
    (!branch.is_empty()).then(|| branch.to_owned())
}

/// Parse porcelain v1 `-z` bytes (with optional `--branch` header) into the
/// branch name, detailed per-file states (#518), and explorer badges.
fn parse_porcelain_detailed(
    output: &[u8],
    work_tree: &Path,
) -> (
    Option<String>,
    HashMap<PathBuf, FileGitState>,
    HashMap<PathBuf, Badge>,
) {
    let mut branch = None;
    let mut states = HashMap::new();
    let mut badges = HashMap::new();
    let mut entries = output.split(|&b| b == 0).filter(|e| !e.is_empty());
    while let Some(entry) = entries.next() {
        if entry.starts_with(b"## ") {
            branch = parse_branch_header(entry);
            continue;
        }
        if entry.len() < 3 || entry[2] != b' ' {
            continue;
        }
        let (x, y) = (entry[0], entry[1]);
        let path = &entry[3..];
        // Rename/copy entries repeat the original path as a second
        // NUL-terminated field; consume it so it is not read as an entry.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            entries.next();
        }
        let abs = work_tree.join(OsStr::from_bytes(path));
        let state = if x == b'?' && y == b'?' {
            FileGitState::Untracked
        } else if x != b' ' && y != b' ' {
            FileGitState::Both
        } else if x != b' ' {
            FileGitState::Staged
        } else if y != b' ' {
            FileGitState::Unstaged
        } else {
            FileGitState::Clean
        };
        states.insert(abs.clone(), state);
        // Deletions produce no badge.
        if x == b'D' || y == b'D' {
            continue;
        }
        let badge = if x == b'?' && y == b'?' {
            Badge::Untracked
        } else {
            Badge::Modified
        };
        badges.insert(abs, badge);
    }
    (branch, states, badges)
}

/// Parse porcelain v1 `-z` bytes into absolute-path badges relative to
/// `work_tree`. Entries are NUL-terminated; rename and copy entries carry
/// a second NUL-terminated original path that is consumed and ignored (the
/// new path carries the badge).
#[cfg(test)]
fn parse_porcelain(output: &[u8], work_tree: &Path) -> HashMap<PathBuf, Badge> {
    parse_porcelain_detailed(output, work_tree).2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(work_tree: &str, output: &str) -> HashMap<PathBuf, Badge> {
        parse_porcelain(output.as_bytes(), Path::new(work_tree))
    }

    #[test]
    fn untracked_entries_map_individually_including_nested() {
        let badges = parse("/repo", "?? notes.txt\0?? src/deep/nested/mod.rs\0");
        assert_eq!(badges[Path::new("/repo/notes.txt")], Badge::Untracked);
        assert_eq!(
            badges[Path::new("/repo/src/deep/nested/mod.rs")],
            Badge::Untracked
        );
    }

    #[test]
    fn rename_entries_consume_their_original_path() {
        let badges = parse("/repo", "R  new-name.txt\0old-name.txt\0 M plain.txt\0");
        assert_eq!(badges[Path::new("/repo/new-name.txt")], Badge::Modified);
        assert_eq!(badges[Path::new("/repo/plain.txt")], Badge::Modified);
        assert!(
            !badges.contains_key(Path::new("/repo/old-name.txt")),
            "the original path must not become a badge of its own"
        );
    }

    #[test]
    fn copy_entries_carry_the_new_path_only() {
        let badges = parse("/repo", "C  copy.txt\0original.txt\0");
        assert_eq!(badges[Path::new("/repo/copy.txt")], Badge::Modified);
        assert!(!badges.contains_key(Path::new("/repo/original.txt")));
    }

    #[test]
    fn staged_unstaged_and_combined_map_to_modified() {
        let badges = parse(
            "/repo",
            "M  staged.txt\0MM both.txt\0 M unstaged.txt\0A  added.txt\0",
        );
        for name in ["staged.txt", "both.txt", "unstaged.txt", "added.txt"] {
            assert_eq!(badges[Path::new(&format!("/repo/{name}"))], Badge::Modified);
        }
    }

    #[test]
    fn deletion_entries_produce_no_badge() {
        let badges = parse("/repo", "D  gone.txt\0 D  also-gone.txt\0 M kept.txt\0");
        assert!(!badges.contains_key(Path::new("/repo/gone.txt")));
        assert!(!badges.contains_key(Path::new("/repo/also-gone.txt")));
        assert_eq!(badges[Path::new("/repo/kept.txt")], Badge::Modified);
    }

    #[test]
    fn paths_with_spaces_quotes_and_unicode_map_raw() {
        let badges = parse(
            "/repo",
            "?? my file with spaces.txt\0?? quote\"name.md\0?? ünïcode-πath.rs\0",
        );
        assert_eq!(
            badges[Path::new("/repo/my file with spaces.txt")],
            Badge::Untracked
        );
        assert_eq!(badges[Path::new("/repo/quote\"name.md")], Badge::Untracked);
        assert_eq!(badges[Path::new("/repo/ünïcode-πath.rs")], Badge::Untracked);
    }

    #[test]
    fn malformed_entries_are_skipped() {
        let badges = parse("/repo", "junk\0\0?? fine.txt\0x\0");
        assert_eq!(badges.len(), 1);
        assert_eq!(badges[Path::new("/repo/fine.txt")], Badge::Untracked);
    }

    /// Integration through the real subprocess surface, when git exists:
    /// a temp repository with tracked and untracked files queried from the
    /// work-tree root and from a subdirectory root, shared by two roots.
    #[test]
    fn real_status_queries_share_one_work_tree_result() {
        if Command::new("git").arg("--version").output().is_err() {
            return; // git unavailable: degrade like production would
        }
        let dir = std::env::temp_dir().join(format!("omni-git-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/deeper")).unwrap();
        // git reports resolved paths (macOS /var → /private/var).
        let dir = dir.canonicalize().unwrap();
        let run = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        run(&["init", "-q"]);
        std::fs::write(dir.join("tracked.txt"), "one\n").unwrap();
        std::fs::write(dir.join("sub/deeper/inner.txt"), "two\n").unwrap();
        run(&["add", "tracked.txt", "sub/deeper/inner.txt"]);
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "init",
            "--",
        ]);
        std::fs::write(dir.join("tracked.txt"), "one changed\n").unwrap();
        std::fs::write(dir.join("sub/deeper/new-untracked.txt"), "three\n").unwrap();

        let root = dir.clone();
        let sub = dir.join("sub");
        let badges = badges_for_roots(&[root.clone(), sub.clone(), root.clone()])
            .expect("a fresh repository's status query succeeds");

        assert_eq!(
            badges[&dir.join("tracked.txt")],
            Badge::Modified,
            "tracked change badges Modified from any root"
        );
        assert_eq!(
            badges[&dir.join("sub/deeper/new-untracked.txt")],
            Badge::Untracked,
            "untracked file badges from a subdirectory root with absolute mapping"
        );
        // Exactly Modified and Untracked exist.
        for badge in badges.values() {
            assert!(matches!(badge, Badge::Modified | Badge::Untracked));
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn detailed_parse_extracts_branch_and_per_file_states() {
        let raw = b"## main...origin/main\0M  staged.rs\0 M unstaged.rs\0MM both.rs\0?? new.rs\0";
        let (branch, states, badges) = parse_porcelain_detailed(raw, Path::new("/repo"));
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(states[Path::new("/repo/staged.rs")], FileGitState::Staged);
        assert_eq!(
            states[Path::new("/repo/unstaged.rs")],
            FileGitState::Unstaged
        );
        assert_eq!(states[Path::new("/repo/both.rs")], FileGitState::Both);
        assert_eq!(states[Path::new("/repo/new.rs")], FileGitState::Untracked);
        assert_eq!(badges.len(), 4);

        assert_eq!(
            parse_branch_header(b"## No commits yet on feature/x").as_deref(),
            Some("feature/x")
        );
        assert_eq!(
            parse_branch_header(b"## HEAD (no branch)").as_deref(),
            Some("HEAD (no branch)")
        );
    }

    #[test]
    fn inspector_git_status_tracks_stage_commit_branch_switch_and_vanishes_outside_repo() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("omni-git-inspector-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("omni-git-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let dir = dir.canonicalize().unwrap();
        let outside = outside.canonicalize().unwrap();

        let outside_file = outside.join("plain.txt");
        std::fs::write(&outside_file, "hello").unwrap();
        assert_eq!(inspector_git_status(&outside_file), None);

        let run = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        run(&["init", "-q", "-b", "main"]);
        let file = dir.join("work.txt");
        std::fs::write(&file, "v1\n").unwrap();
        let info = inspector_git_status(&file).unwrap();
        assert_eq!(info.branch, "main");
        assert_eq!(info.state, FileGitState::Untracked);

        run(&["add", "work.txt"]);
        assert_eq!(
            inspector_git_status(&file).unwrap().state,
            FileGitState::Staged
        );

        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "init",
        ]);
        assert_eq!(
            inspector_git_status(&file).unwrap().state,
            FileGitState::Clean
        );

        std::fs::write(&file, "v2\n").unwrap();
        assert_eq!(
            inspector_git_status(&file).unwrap().state,
            FileGitState::Unstaged
        );

        run(&["checkout", "-qb", "topic"]);
        let info = inspector_git_status(&file).unwrap();
        assert_eq!(info.branch, "topic");
        assert_eq!(info.state, FileGitState::Unstaged);

        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(outside).ok();
    }
}
