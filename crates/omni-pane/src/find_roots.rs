//! GPUI-free scan engine behind "Find & Replace Across Roots".
//!
//! Walks the workspace's explorer roots under the same constraints as the
//! file finder (entry and file caps, `.git`/`node_modules`/`target` skip
//! list), extracts text through [`omni_core::read_text`] so exactly the
//! files the editor can open are searched, prefers live buffer text over
//! disk text, and returns capped, path-ordered line matches. The later
//! panel slice runs [`scan_roots`] on the background executor; this module
//! holds no GPUI types.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Search text and case behavior for one scan.
#[derive(Debug, Clone)]
pub struct FindQuery {
    pub text: String,
    /// When false (the default), matching ignores case.
    pub exact_case: bool,
}

/// Walker and display caps. Defaults mirror the file finder's constraints
/// and the panel's display cap.
#[derive(Debug, Clone)]
pub struct ScanLimits {
    /// Stop the walk after visiting this many directory entries.
    pub max_visited: usize,
    /// Stop the walk after collecting this many files.
    pub max_files: usize,
    /// Cap the returned match set.
    pub max_matches: usize,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_visited: 20_000,
            max_files: 10_000,
            max_matches: 1_000,
        }
    }
}

/// One literal match: file path, 1-based line number, 0-based character
/// column of the match start, and a trimmed single-line preview of the
/// matching line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootMatch {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub preview: String,
}

/// Ordered matches plus explicit truncation signals.
#[derive(Debug, Clone, Default)]
pub struct ScanOutcome {
    pub matches: Vec<RootMatch>,
    /// The 1,000-match display cap stopped match collection.
    pub truncated: bool,
    /// A walk cap (visited entries or files) stopped the walk early.
    pub walk_capped: bool,
    /// Integrity stamps for every file that yielded matches, captured when
    /// the scan read it. Replace All re-checks them before staging so a
    /// file that changed on disk since the scan is skipped as stale.
    pub stamps: Vec<FileStamp>,
}

/// A scanned file's length and modification time at scan time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    pub path: PathBuf,
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
}

/// Whether a file still carries the scan-time stamp: the current
/// `(len, modified)` metadata must equal the recorded values. `None`
/// current metadata (unreadable file) never matches.
pub fn stamp_matches_len_modified(
    len: u64,
    modified: Option<std::time::SystemTime>,
    current: Option<(u64, Option<std::time::SystemTime>)>,
) -> bool {
    current.is_some_and(|(current_len, current_modified)| {
        current_len == len && current_modified == modified
    })
}

/// Directories the walk never descends into.
fn skipped_dir(name: &str) -> bool {
    matches!(name, ".git" | "node_modules" | "target")
}

/// Collect searchable files under `roots` with the file finder's caps and
/// skip list. Returns the sorted file list and whether a cap stopped the
/// walk early. Pure filesystem work; no GPUI types.
pub fn walk_files(roots: &[PathBuf], limits: &ScanLimits) -> (Vec<PathBuf>, bool) {
    let mut files = Vec::new();
    let mut dirs: Vec<PathBuf> = roots.to_vec();
    let mut visited = 0usize;
    let mut capped = false;
    while let Some(dir) = dirs.pop() {
        if visited >= limits.max_visited {
            capped = true;
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited >= limits.max_visited {
                capped = true;
                break;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    if !skipped_dir(name) {
                        dirs.push(entry.path());
                    }
                }
            } else if kind.is_file() {
                if files.len() >= limits.max_files {
                    capped = true;
                    break;
                }
                files.push(entry.path());
            }
        }
    }
    files.sort();
    (files, capped)
}

/// Text for one candidate file: the live buffer's text when the document is
/// open, otherwise the disk text through the shared editor reader, so
/// exactly the files the editor can open are searched. `None` skips the
/// file (unreadable, binary or over the 16 MiB editor limit).
fn file_text(path: &Path, live_buffers: &HashMap<PathBuf, String>) -> Option<String> {
    if let Some(text) = live_buffers.get(path) {
        return Some(text.clone());
    }
    omni_core::read_text(path).ok()
}

/// Non-overlapping, left-to-right byte offsets of `query` within one line,
/// honoring the case option. Offsets always refer to the original line.
/// Case-insensitive matching folds ASCII bytes, so offsets stay exact for
/// every query (multi-byte UTF-8 text is matched byte-exactly); Unicode
/// case folding is intentionally not applied because it would misalign
/// offsets when folding changes byte lengths.
fn line_matches(line: &str, query: &FindQuery) -> Vec<usize> {
    let mut hits = Vec::new();
    if query.text.is_empty() {
        return hits;
    }
    let bytes = line.as_bytes();
    let needle = query.text.as_bytes();
    if query.exact_case {
        let mut from = 0usize;
        while let Some(at) = line[from..].find(&query.text) {
            let at = from + at;
            hits.push(at);
            from = at + query.text.len();
        }
        return hits;
    }
    let mut at = 0usize;
    while at + needle.len() <= bytes.len() {
        if bytes[at..at + needle.len()].eq_ignore_ascii_case(needle) {
            hits.push(at);
            at += needle.len();
        } else {
            at += 1;
        }
        while at < bytes.len() && !line.is_char_boundary(at) {
            at += 1;
        }
    }
    hits
}

/// Scan the explorer roots for literal matches. Matches carry the file
/// path, a 1-based line number and a trimmed single-line preview, ordered
/// by file path with within-file matches in reading order. Queries are
/// matched per line; cross-line queries match nothing.
pub fn scan_roots(
    roots: &[PathBuf],
    live_buffers: &HashMap<PathBuf, String>,
    query: &FindQuery,
    limits: &ScanLimits,
) -> ScanOutcome {
    let (files, walk_capped) = walk_files(roots, limits);
    let mut outcome = ScanOutcome {
        walk_capped,
        ..ScanOutcome::default()
    };
    for path in files {
        let Some(text) = file_text(&path, live_buffers) else {
            continue;
        };
        let mut file_matches = Vec::new();
        for (index, line) in text.lines().enumerate() {
            for at in line_matches(line, query) {
                if outcome.matches.len() + file_matches.len() >= limits.max_matches {
                    outcome.truncated = true;
                    outcome.matches.extend(file_matches);
                    return outcome;
                }
                file_matches.push(RootMatch {
                    path: path.clone(),
                    line: index + 1,
                    column: line[..at].chars().count(),
                    preview: line.trim().to_string(),
                });
            }
        }
        if !file_matches.is_empty() {
            // Stamp matched files at read time so Replace All can skip a
            // file that changed on disk since the scan.
            if let Ok(metadata) = fs::metadata(&path) {
                outcome.stamps.push(FileStamp {
                    path: path.clone(),
                    len: metadata.len(),
                    modified: metadata.modified().ok(),
                });
            }
            outcome.matches.extend(file_matches);
        }
    }
    outcome
}

/// Why Replace All left one file untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// The file has unsaved edits; staging would clobber them.
    Dirty,
    /// The file's text changed since the scan; the offsets no longer hold.
    Stale,
}

/// Replace All's per-file verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaceDecision {
    /// Every scanned match was replaced in the returned text.
    Replaced {
        count: usize,
        text: String,
    },
    Skipped(SkipReason),
}

/// Apply replacements back-to-front over ascending match offsets so each
/// earlier offset stays valid while later ones are applied. Returns `None`
/// when an offset is out of bounds or not on a char boundary.
pub fn apply_replacements(
    text: &str,
    match_offsets: &[usize],
    match_len: usize,
    replacement: &str,
) -> Option<String> {
    let mut out = text.to_string();
    // Back-to-front: each application leaves every earlier offset valid.
    for &at in match_offsets.iter().rev() {
        if at + match_len > out.len()
            || !out.is_char_boundary(at)
            || !out.is_char_boundary(at + match_len)
        {
            return None;
        }
        out.replace_range(at..at + match_len, replacement);
    }
    Some(out)
}

/// Split `text` on `\n` (trimming a trailing `\r`) and call
/// `f(line, line_start_byte)` per line. Shared walk for the offset and
/// staging helpers.
fn for_each_line<F: FnMut(&str, usize)>(text: &str, mut f: F) {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let newline = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| pos + i);
        let end = newline.unwrap_or(bytes.len());
        let line_end = if end > pos && bytes[end - 1] == b'\r' {
            end - 1
        } else {
            end
        };
        f(&text[pos..line_end], pos);
        match newline {
            Some(n) => pos = n + 1,
            None => break,
        }
    }
}

/// Byte offsets of every non-overlapping match of `query` across a whole
/// text, ascending. Offsets are exact byte positions in `text`, including
/// across `\n` and `\r\n` line endings.
pub fn match_offsets(text: &str, query: &FindQuery) -> Vec<usize> {
    let mut offsets = Vec::new();
    for_each_line(text, |line, start| {
        for at in line_matches(line, query) {
            offsets.push(start + at);
        }
    });
    offsets
}

/// Staging check for a file whose scan snapshot is not retained: stage
/// only when the current text still yields exactly the scanned matches
/// (same lines and columns), then apply through the replace engine.
pub fn plan_replace_matches(
    current_text: &str,
    scanned: &[(usize, usize)],
    query: &FindQuery,
    match_len: usize,
    replacement: &str,
) -> ReplaceDecision {
    let mut current_positions = Vec::new();
    let mut line = 1usize;
    for_each_line(current_text, |text_line, _start| {
        for at in line_matches(text_line, query) {
            current_positions.push((line, text_line[..at].chars().count()));
        }
        line += 1;
    });
    if current_positions != scanned {
        return ReplaceDecision::Skipped(SkipReason::Stale);
    }
    let offsets = match_offsets(current_text, query);
    match apply_replacements(current_text, &offsets, match_len, replacement) {
        Some(text) => ReplaceDecision::Replaced {
            count: scanned.len(),
            text,
        },
        None => ReplaceDecision::Skipped(SkipReason::Stale),
    }
}

/// Decide Replace All for one file: the dirty guard wins, then the stale
/// guard compares the scan snapshot with the file's current text, and only
/// a still-matching clean file is staged through [`apply_replacements`].
pub fn plan_replace(
    scan_text: &str,
    current_text: &str,
    dirty: bool,
    match_offsets: &[usize],
    match_len: usize,
    replacement: &str,
) -> ReplaceDecision {
    if dirty {
        return ReplaceDecision::Skipped(SkipReason::Dirty);
    }
    if current_text != scan_text {
        return ReplaceDecision::Skipped(SkipReason::Stale);
    }
    match apply_replacements(scan_text, match_offsets, match_len, replacement) {
        Some(text) => ReplaceDecision::Replaced {
            count: match_offsets.len(),
            text,
        },
        // The offsets no longer line up with the text; treat as stale.
        None => ReplaceDecision::Skipped(SkipReason::Stale),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static TREE_ID: AtomicU32 = AtomicU32::new(0);

    /// Create a unique temp directory and return its path. The caller
    /// drops the guard to clean up.
    fn temp_tree(tag: &str) -> PathBuf {
        let id = TREE_ID.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "omni-find-roots-{}-{}-{}",
            std::process::id(),
            tag,
            id
        ));
        fs::create_dir_all(&dir).expect("create temp tree");
        dir
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, text).expect("write file");
    }

    fn query(text: &str) -> FindQuery {
        FindQuery {
            text: text.to_string(),
            exact_case: false,
        }
    }

    #[test]
    fn walker_skips_ignored_directories() {
        let root = temp_tree("skips");
        write(&root.join(".git/config"), "needle\n");
        write(&root.join("node_modules/pkg/index.js"), "needle\n");
        write(&root.join("target/debug/out.txt"), "needle\n");
        write(&root.join("src/main.rs"), "needle\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        assert_eq!(outcome.matches.len(), 1);
        assert_eq!(outcome.matches[0].path, root.join("src/main.rs"));
        assert!(!outcome.truncated);
        assert!(!outcome.walk_capped);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn walker_reports_early_stop_by_visited_entries() {
        let root = temp_tree("visited-cap");
        for i in 0..8 {
            write(&root.join(format!("d{i}/f.txt")), "x\n");
        }
        let limits = ScanLimits {
            max_visited: 4,
            max_files: 100,
            max_matches: 1000,
        };
        let (files, capped) = walk_files(&[root.clone()], &limits);
        assert!(capped, "visited cap must be reported");
        assert!(files.len() < 8);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn walker_reports_early_stop_by_file_count() {
        let root = temp_tree("file-cap");
        for i in 0..6 {
            write(&root.join(format!("f{i}.txt")), "x\n");
        }
        let limits = ScanLimits {
            max_visited: 100,
            max_files: 3,
            max_matches: 1000,
        };
        let (files, capped) = walk_files(&[root.clone()], &limits);
        assert_eq!(files.len(), 3);
        assert!(capped, "file cap must be reported");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn binary_and_oversize_files_are_rejected() {
        let root = temp_tree("reject");
        write(&root.join("bin.dat"), "a\0b needle\n");
        let big = "x".repeat(16 * 1024 * 1024) + " needle\n";
        write(&root.join("big.txt"), &big);
        write(&root.join("ok.txt"), "needle\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        assert_eq!(outcome.matches.len(), 1);
        assert_eq!(outcome.matches[0].path, root.join("ok.txt"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn live_buffer_text_wins_over_disk_text() {
        let root = temp_tree("buffer");
        let path = root.join("doc.txt");
        write(&path, "disk only\n");
        let mut live = HashMap::new();
        live.insert(path.clone(), "buffer needle\n".to_string());
        let outcome = scan_roots(
            &[root.clone()],
            &live,
            &query("needle"),
            &ScanLimits::default(),
        );
        assert_eq!(outcome.matches.len(), 1);
        assert!(outcome.matches[0].preview.contains("buffer"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn line_numbers_and_previews_are_reported() {
        let root = temp_tree("lines");
        write(&root.join("doc.txt"), "first\nsecond needle here\nthird\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        assert_eq!(outcome.matches.len(), 1);
        assert_eq!(outcome.matches[0].line, 2);
        assert_eq!(outcome.matches[0].preview, "second needle here");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn match_columns_are_zero_based_char_offsets() {
        let root = temp_tree("columns");
        // "needle" starts at character 7 of the second line, in both case modes.
        write(&root.join("doc.txt"), "first\nsecond Needle here\nthird\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        assert_eq!(outcome.matches.len(), 1);
        assert_eq!(outcome.matches[0].column, 7);
        let exact = FindQuery {
            text: "Needle".to_string(),
            exact_case: true,
        };
        let outcome = scan_roots(&[root], &HashMap::new(), &exact, &ScanLimits::default());
        assert_eq!(outcome.matches[0].column, 7);
    }

    #[test]
    fn occurrences_are_non_overlapping_and_left_to_right() {
        let root = temp_tree("overlap");
        write(&root.join("doc.txt"), "aaaaa\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("aa"),
            &ScanLimits::default(),
        );
        assert_eq!(
            outcome.matches.len(),
            2,
            "\"aa\" in \"aaaaa\" matches twice"
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn case_option_switches_between_insensitive_and_exact() {
        let root = temp_tree("case");
        write(&root.join("doc.txt"), "Needle needle NEEDLE\n");
        let insensitive = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        assert_eq!(insensitive.matches.len(), 3);
        let exact = FindQuery {
            text: "needle".to_string(),
            exact_case: true,
        };
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &exact,
            &ScanLimits::default(),
        );
        assert_eq!(outcome.matches.len(), 1);
        assert_eq!(outcome.matches[0].line, 1);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn match_cap_sets_the_truncation_flag() {
        let root = temp_tree("cap");
        write(&root.join("doc.txt"), "hit hit hit hit\n");
        let limits = ScanLimits {
            max_visited: 100,
            max_files: 100,
            max_matches: 3,
        };
        let outcome = scan_roots(&[root.clone()], &HashMap::new(), &query("hit"), &limits);
        assert_eq!(outcome.matches.len(), 3);
        assert!(outcome.truncated);
        assert!(!outcome.walk_capped);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn results_are_ordered_by_path_then_reading_order() {
        let root = temp_tree("order");
        write(&root.join("b.txt"), "one two one\n");
        write(&root.join("a.txt"), "one\n");
        write(&root.join("c.txt"), "one\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("one"),
            &ScanLimits::default(),
        );
        let paths: Vec<&Path> = outcome.matches.iter().map(|m| m.path.as_path()).collect();
        assert_eq!(
            paths,
            vec![
                root.join("a.txt").as_path(),
                root.join("b.txt").as_path(),
                root.join("b.txt").as_path(),
                root.join("c.txt").as_path(),
            ]
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn empty_query_matches_nothing() {
        let root = temp_tree("empty");
        write(&root.join("doc.txt"), "text\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query(""),
            &ScanLimits::default(),
        );
        assert!(outcome.matches.is_empty());
        assert!(!outcome.truncated);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn replacements_apply_back_to_front() {
        // Two one-byte matches with a two-byte replacement: applied later
        // offset first, so the earlier offset stays valid.
        let out = apply_replacements("aaaa", &[1, 2], 1, "QQ").expect("apply");
        assert_eq!(out, "aQQQQa");
    }

    #[test]
    fn adjacent_matches_replace_cleanly() {
        // "aa" in "aaaaa": non-overlapping but adjacent, offsets 0 and 2.
        let out = apply_replacements("aaaaa", &[0, 2], 2, "-").expect("apply");
        assert_eq!(out, "--a");
    }

    #[test]
    fn overlapping_adjacent_matches_replace_cleanly() {
        // "ab" in "abab": each match ends where the next begins.
        let out = apply_replacements("abab", &[0, 2], 2, "X").expect("apply");
        assert_eq!(out, "XX");
    }

    #[test]
    fn out_of_bounds_offsets_do_not_panic() {
        assert_eq!(apply_replacements("abc", &[5], 1, "X"), None);
        assert_eq!(apply_replacements("abc", &[1, 9], 1, "X"), None);
    }

    #[test]
    fn dirty_files_are_skipped_not_rewritten() {
        let decision = plan_replace("same", "same", true, &[0], 4, "X");
        assert_eq!(decision, ReplaceDecision::Skipped(SkipReason::Dirty));
    }

    #[test]
    fn stale_and_fresh_files_are_decided_both_ways() {
        // Text changed since the scan: stale.
        let stale = plan_replace("scan text", "scan text!", false, &[0], 4, "X");
        assert_eq!(stale, ReplaceDecision::Skipped(SkipReason::Stale));
        // Text still matches the scan snapshot: staged.
        let fresh = plan_replace("scan text", "scan text", false, &[5], 4, "X");
        assert_eq!(
            fresh,
            ReplaceDecision::Replaced {
                count: 1,
                text: "scan X".to_string()
            }
        );
    }

    #[test]
    fn match_offsets_span_whole_text_including_crlf() {
        let text = "ab ab\r\nab\nplain";
        let offsets = match_offsets(text, &query("ab"));
        // Offsets are exact byte positions: (0,0) "ab", (3,3), then the
        // second line's "ab" after "\r\n".
        assert_eq!(offsets, vec![0, 3, 7]);
        let out = apply_replacements(text, &offsets, 2, "-").expect("apply");
        assert_eq!(out, "- -\r\n-\nplain");
    }

    #[test]
    fn staging_still_matches_only_when_scanned_positions_hold() {
        let q = query("needle");
        let text = "first\nneedle here\nneedle again\n";
        let scanned = [(2, 0), (3, 0)];
        // Same matches: stages.
        let fresh = plan_replace_matches(text, &scanned, &q, 6, "pin");
        assert_eq!(
            fresh,
            ReplaceDecision::Replaced {
                count: 2,
                text: "first\npin here\npin again\n".to_string()
            }
        );
        // Text drifted: a new match appeared and one vanished — stale.
        let drifted = "needle here\nneedle again\nextra needle\n";
        let decision = plan_replace_matches(drifted, &scanned, &q, 6, "pin");
        assert_eq!(decision, ReplaceDecision::Skipped(SkipReason::Stale));
    }

    #[test]
    fn matched_files_carry_integrity_stamps_and_checks_reject_drift() {
        let root = temp_tree("stamps");
        write(&root.join("doc.txt"), "needle\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        assert_eq!(outcome.stamps.len(), 1);
        let stamp = &outcome.stamps[0];
        assert_eq!(stamp.path, root.join("doc.txt"));
        assert_eq!(stamp.len, "needle\n".len() as u64);
        // Same metadata matches; a changed length never does.
        assert!(stamp_matches_len_modified(
            stamp.len,
            stamp.modified,
            Some((stamp.len, stamp.modified))
        ));
        assert!(!stamp_matches_len_modified(
            stamp.len,
            stamp.modified,
            Some((stamp.len + 1, stamp.modified))
        ));
        assert!(!stamp_matches_len_modified(stamp.len, stamp.modified, None));
        fs::remove_dir_all(&root).ok();
    }
}
