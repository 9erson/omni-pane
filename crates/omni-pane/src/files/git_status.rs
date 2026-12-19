//! GPUI-free git status badges for the explorer: given the browsed roots,
//! resolve each root's owning work tree, run the read-only NUL-delimited
//! porcelain v1 status query once per work tree, and map absolute file
//! paths to exactly one of two badges — [`Badge::Modified`] or
//! [`Badge::Untracked`]. Untracked files report individually (never
//! collapsed into directories); deletions produce no badge.
//!
//! The only subprocess invocations here are the two read-only queries
//! (`rev-parse --show-toplevel` and `status --porcelain=v1 -z`) — never
//! any VCS write — and every failure mode (missing git, a root outside any
//! work tree, a failing query) degrades silently to no statuses. The
//! module imports nothing from the UI layer; callers spawn [`badges_for_roots`]
//! as background work so nothing blocks.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The badge a file carries in the explorer tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge {
    /// Any tracked change, staged or unstaged, including renames and copies.
    Modified,
    /// Present in the work tree but not tracked.
    Untracked,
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
/// matter how many roots point into it.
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
        match status_query(&work_tree) {
            Some(output) => badges.extend(parse_porcelain(&output, &work_tree)),
            None => any_query_failed = true,
        }
    }
    if any_query_failed { None } else { Some(badges) }
}

/// The work tree owning `root`, or `None` when git is missing, the root
/// does not exist, or the root sits outside any work tree.
fn work_tree_of(root: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let trimmed = String::from_utf8_lossy(&output.stdout);
    let trimmed = trimmed.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(OsString::from(trimmed)))
}

/// The NUL-delimited porcelain v1 status bytes for `work_tree`, with
/// untracked files reported individually.
fn status_query(work_tree: &Path) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(work_tree)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

/// Parse porcelain v1 `-z` bytes into absolute-path badges relative to
/// `work_tree`. Entries are NUL-terminated; rename and copy entries carry
/// a second NUL-terminated original path that is consumed and ignored (the
/// new path carries the badge).
fn parse_porcelain(output: &[u8], work_tree: &Path) -> HashMap<PathBuf, Badge> {
    let mut badges = HashMap::new();
    let mut entries = output.split(|&b| b == 0).filter(|e| !e.is_empty());
    while let Some(entry) = entries.next() {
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
        // Deletions produce no badge.
        if x == b'D' || y == b'D' {
            continue;
        }
        let badge = if x == b'?' && y == b'?' {
            Badge::Untracked
        } else {
            Badge::Modified
        };
        badges.insert(work_tree.join(OsStr::from_bytes(path)), badge);
    }
    badges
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
}
