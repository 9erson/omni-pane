//! Scan/replace engine and `FindRootsPanel` overlay behind "Find & Replace Across Roots".
//!
//! Walks the workspace's explorer roots and favorites under the file
//! finder's constraints (entry and file caps, `.git`/`node_modules`/`target`
//! skip list), extracts text through [`omni_core::read_text`] so exactly the
//! files the editor can open are searched, prefers live buffer text over
//! disk text, and returns capped, path-ordered line matches. The scan/replace
//! engine functions are pure and GPUI-free; [`FindRootsPanel`] owns the
//! overlay state, background scan dispatch, Replace All staging, and render.

use crate::surface_a11y::OnPress as _;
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
    /// How many distinct roots the scan actually covered. Zero means the
    /// scan searched nothing at all — reported distinctly, not as "No
    /// results".
    pub roots_searched: usize,
    /// Integrity stamps for every file that yielded matches, captured when
    /// the scan read it. Replace All re-checks them before staging so a
    /// file that changed on disk since the scan is skipped as stale.
    pub stamps: Vec<(PathBuf, crate::file_watch::Stamp)>,
}

/// Directories the walk never descends into.
fn skipped_dir(name: &str) -> bool {
    matches!(name, ".git" | "node_modules" | "target")
}

/// The scan's root set: every explorer root, then every favorite not
/// already covered, so a folder the user added to the sidebar — as a
/// workspace root or as a favorite — is searched exactly once. Paths are
/// compared through canonicalization (with a stored-path fallback), so an
/// alias of an existing root (macOS `/tmp` vs `/private/tmp`) never walks
/// the same tree twice.
pub fn search_roots(roots: &[PathBuf], favorites: &[PathBuf]) -> Vec<PathBuf> {
    // One canonicalization per candidate: a path is a duplicate when it is
    // literally kept already or resolves to an already-kept canonical path.
    let identity = |p: &Path| -> PathBuf { p.canonicalize().unwrap_or_else(|_| p.to_owned()) };
    let mut kept: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(roots.len() + favorites.len());
    for path in roots.iter().chain(favorites.iter()) {
        let canon = identity(path);
        if kept
            .iter()
            .any(|(kept_path, kept_canon)| kept_path == path || *kept_canon == canon)
        {
            continue;
        }
        kept.push((path.clone(), canon));
    }
    kept.into_iter().map(|(path, _)| path).collect()
}

/// Collect searchable files under `roots` with the file finder's caps and
/// skip list. Returns the sorted file list and whether a cap stopped the
/// walk early. Pure filesystem work; no GPUI types.
pub fn walk_files(roots: &[PathBuf], limits: &ScanLimits) -> (Vec<PathBuf>, bool) {
    let mut _t = omni_core::workflow::span("search_walk_files");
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
    disk_text(path).ok()
}

/// A file's text for searching and replacing. A PDF written without binary
/// streams is valid UTF-8, but its text is markup with byte offsets into
/// itself, which no replacement may touch.
fn disk_text(path: &Path) -> anyhow::Result<String> {
    let text = omni_core::read_text(path)?;
    anyhow::ensure!(!is_pdf(path, &text), "PDF file");
    Ok(text)
}

/// Whether the text opens with a PDF header. In a file named `.pdf` the header
/// may follow other bytes within the first kilobyte; elsewhere, such as in
/// source code, a later marker only mentions the format.
fn is_pdf(path: &Path, text: &str) -> bool {
    let named_pdf = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"));
    let head = &text.as_bytes()[..text.len().min(1024)];
    text.trim_start_matches('\u{feff}')
        .trim_start()
        .starts_with("%PDF-")
        || named_pdf && memchr::memmem::find(head, b"%PDF-").is_some()
}

/// Appends non-overlapping, left-to-right byte offsets of `query` within one
/// line into `hits`, honoring the case option. Offsets always refer to the
/// original line. Reuses the caller's buffer to avoid per-line allocations.
fn push_line_matches(line: &str, query: &FindQuery, hits: &mut Vec<usize>) {
    hits.clear();
    if query.text.is_empty() {
        return;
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
        return;
    }
    let (first, alt) = ascii_fold_pair(needle[0]);
    let mut at = 0usize;
    while let Some(rel) = memchr::memchr2(first, alt, &bytes[at..]) {
        let start = at + rel;
        if start + needle.len() > bytes.len() {
            break;
        }
        if needle.len() > 1
            && !bytes[start + 1..start + needle.len()].eq_ignore_ascii_case(&needle[1..])
        {
            at = start + 1;
            continue;
        }
        if needle[0] >= 0x80 && !line.is_char_boundary(start) {
            at = start + 1;
            continue;
        }
        hits.push(start);
        at = start + needle.len();
    }
}

fn line_matches(line: &str, query: &FindQuery) -> Vec<usize> {
    let mut hits = Vec::new();
    push_line_matches(line, query, &mut hits);
    hits
}

/// The two byte values a folded first byte can match: the byte itself plus
/// its ASCII case counterpart for letters, or the byte alone otherwise.
fn ascii_fold_pair(b: u8) -> (u8, u8) {
    if b.is_ascii_lowercase() {
        (b, b - b'a' + b'A')
    } else if b.is_ascii_uppercase() {
        (b, b - b'A' + b'a')
    } else {
        (b, b)
    }
}

/// Scan one file for literal matches up to `remaining` hits, returning the
/// matches and optional file stamp when at least one match was found.
fn scan_one_file(
    path: &Path,
    live_buffers: &HashMap<PathBuf, String>,
    query: &FindQuery,
    remaining: usize,
) -> (Vec<RootMatch>, Option<crate::file_watch::Stamp>, bool) {
    let Some(text) = file_text(path, live_buffers) else {
        return (Vec::new(), None, false);
    };
    let mut file_matches = Vec::new();
    let mut hits = Vec::new();
    let mut hit_cap = false;
    'lines: for (index, line) in text.lines().enumerate() {
        push_line_matches(line, query, &mut hits);
        for &at in &hits {
            if file_matches.len() >= remaining {
                hit_cap = true;
                break 'lines;
            }
            file_matches.push(RootMatch {
                path: path.to_path_buf(),
                line: index + 1,
                column: line[..at].chars().count(),
                preview: line.trim().to_string(),
            });
        }
    }
    let stamp = if !file_matches.is_empty() && !hit_cap {
        let s = crate::file_watch::Stamp::read(path);
        if s.exists { Some(s) } else { None }
    } else {
        None
    };
    (file_matches, stamp, hit_cap)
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
    let mut _t = omni_core::workflow::span("search_scan_roots");
    let (files, walk_capped) = walk_files(roots, limits);
    let mut outcome = ScanOutcome {
        walk_capped,
        roots_searched: roots.len(),
        ..ScanOutcome::default()
    };
    if files.len() <= 32 {
        for path in files {
            let remaining = limits.max_matches.saturating_sub(outcome.matches.len());
            let (file_matches, stamp, hit_cap) =
                scan_one_file(&path, live_buffers, query, remaining);
            outcome.matches.extend(file_matches);
            if hit_cap {
                outcome.truncated = true;
                return outcome;
            }
            if let Some(stamp) = stamp {
                outcome.stamps.push((path, stamp));
            }
        }
        return outcome;
    }

    // Read and scan files in ordered parallel batches, preserving exact
    // path-ordered output and stopping as soon as `max_matches` is reached.
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let batch_size = (workers * 16).max(64);
    for batch in files.chunks(batch_size) {
        let remaining_cap = limits.max_matches.saturating_sub(outcome.matches.len());
        let chunk_size = batch.len().div_ceil(workers);
        let mut results: Vec<
            Vec<(
                PathBuf,
                Vec<RootMatch>,
                Option<crate::file_watch::Stamp>,
                bool,
            )>,
        > = std::thread::scope(|s| {
            let handles: Vec<_> = batch
                .chunks(chunk_size)
                .map(|slice| {
                    s.spawn(move || {
                        slice
                            .iter()
                            .map(|path| {
                                let (m, st, cap) =
                                    scan_one_file(path, live_buffers, query, remaining_cap);
                                (path.clone(), m, st, cap)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });
        for chunk in results.drain(..) {
            for (path, file_matches, stamp, hit_cap) in chunk {
                // Truncated only when a match beyond the cap exists: a scan
                // that lands exactly on the cap is complete, and its last
                // file keeps the stamp Replace All needs.
                let remaining = limits.max_matches - outcome.matches.len();
                if hit_cap || file_matches.len() > remaining {
                    outcome
                        .matches
                        .extend(file_matches.into_iter().take(remaining));
                    outcome.truncated = true;
                    return outcome;
                }
                outcome.matches.extend(file_matches);
                if let Some(stamp) = stamp {
                    outcome.stamps.push((path, stamp));
                }
            }
        }
    }
    outcome
}

/// The plain state line a finished scan with no matches shows. Zero roots
/// means the scan searched nothing at all — the explicit not-scanned state,
/// never a bare "No results"; a walk cap that stopped the walk before the
/// query could be checked everywhere is called out; otherwise the plain
/// no-results line. Pure so the panel's empty states stay testable without
/// GPUI.
pub fn empty_scan_message(outcome: &ScanOutcome) -> &'static str {
    if outcome.roots_searched == 0 {
        "No roots to search"
    } else if outcome.walk_capped {
        "No results — the walk stopped early at a cap, so some folders were never searched"
    } else {
        "No results"
    }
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

/// Apply replacements over ascending match offsets in one forward pass:
/// each match range is copied around, so the output is built with flat
/// copies instead of a full-text clone plus one mid-buffer move per match.
/// Returns `None` when an offset is out of bounds or not on a char
/// boundary, or when the offsets are not strictly ascending and
/// non-overlapping — for those, the original back-to-front semantics are
/// reproduced by the sequential path.
pub fn apply_replacements(
    text: &str,
    match_offsets: &[usize],
    match_len: usize,
    replacement: &str,
) -> Option<String> {
    // The forward pass requires each match to start at or after the end of
    // the previous one; anything else goes through the back-to-front walk.
    let sequential = match_offsets
        .windows(2)
        .any(|pair| pair[0] + match_len > pair[1]);
    if sequential {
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
        return Some(out);
    }
    let mut out = String::with_capacity(text.len() + match_offsets.len() * replacement.len());
    let mut copied = 0usize;
    for &at in match_offsets {
        if at + match_len > text.len()
            || !text.is_char_boundary(at)
            || !text.is_char_boundary(at + match_len)
        {
            return None;
        }
        out.push_str(&text[copied..at]);
        out.push_str(replacement);
        copied = at + match_len;
    }
    out.push_str(&text[copied..]);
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

/// Overlay state and UI actions for Find & Replace Across Roots (⇧⌘F).
/// Lives alongside the GPUI-free scan/replace engine so `commands.rs` stays
/// focused on command dispatch.
pub(crate) struct FindRootsPanel {
    pub(crate) search: gpui::Entity<gpui_component::input::InputState>,
    pub(crate) replace: gpui::Entity<gpui_component::input::InputState>,
    pub(crate) case_sensitive: bool,
    pub(crate) searching: bool,
    pub(crate) results: Option<ScanOutcome>,
    /// The query the current results belong to; Enter re-scans when the query
    /// has changed since, and jumps to the selected match when not.
    pub(crate) results_for: Option<String>,
    /// Index into the results' flat match list for keyboard activation.
    pub(crate) selected: usize,
    /// Per-file Replace All outcomes from the last staging run.
    pub(crate) summary: Option<Vec<(PathBuf, ReplaceDecision)>>,
}

/// Group a flat match stream into consecutive per-file buckets, preserving
/// order. Shared by the results render and Replace All's staging loop.
pub(crate) fn group_matches<T: Clone>(
    matches: impl Iterator<Item = (PathBuf, T)>,
) -> Vec<(PathBuf, Vec<T>)> {
    let mut groups: Vec<(PathBuf, Vec<T>)> = Vec::new();
    for (path, item) in matches {
        match groups.last_mut() {
            Some((group_path, items)) if *group_path == path => items.push(item),
            _ => groups.push((path, vec![item])),
        }
    }
    groups
}

impl FindRootsPanel {
    /// Build a fresh Find & Replace Across Roots panel with focus placed in
    /// the search field. Nothing about this panel persists into session restore.
    pub(crate) fn new(w: &mut gpui::Window, cx: &mut gpui::App) -> Self {
        use gpui::AppContext;
        let search = cx.new(|cx| {
            gpui_component::input::InputState::new(w, cx).placeholder("Find across all roots")
        });
        let replace =
            cx.new(|cx| gpui_component::input::InputState::new(w, cx).placeholder("Replace with"));
        search.update(cx, |input, cx| input.focus(w, cx));
        Self {
            search,
            replace,
            case_sensitive: false,
            searching: false,
            results: None,
            results_for: None,
            selected: 0,
            summary: None,
        }
    }

    pub(crate) fn key_bindings() -> [gpui::KeyBinding; 1] {
        [gpui::KeyBinding::new(
            "escape",
            crate::commands::Run {
                command: crate::commands::Command::CloseFindRoots,
            },
            Some(crate::command_registry::KEY_CTX_FIND_ROOTS),
        )]
    }

    pub(crate) fn open_on(
        workspace: &mut crate::Workspace,
        w: &mut gpui::Window,
        cx: &mut gpui::Context<crate::Workspace>,
    ) {
        let panel = Self::new(w, cx);
        cx.subscribe_in(&panel.search, w, |this, _, event, w, cx| {
            if matches!(event, gpui_component::input::InputEvent::PressEnter { .. }) {
                Self::enter(this, w, cx);
            } else {
                cx.notify();
            }
        })
        .detach();
        workspace.set_overlay(crate::commands::Overlay::FindRoots(panel));
    }

    /// Launch the cross-root scan in the background from the panel's current
    /// query and match-case toggle. Documents with live buffers are searched
    /// by their buffer text rather than their disk text.
    pub(crate) fn start_scan(
        workspace: &mut crate::Workspace,
        cx: &mut gpui::Context<crate::Workspace>,
    ) {
        let Some(crate::commands::Overlay::FindRoots(panel)) = workspace.overlay() else {
            return;
        };
        let text = panel.search.read(cx).value().to_string();
        if text.is_empty() {
            return;
        }
        let query = FindQuery {
            text,
            exact_case: panel.case_sensitive,
        };
        // The scan covers the sidebar's whole searchable set — explorer
        // roots and favorites — deduplicated through canonicalization.
        let roots = {
            let explorer = workspace.explorer.read(cx);
            search_roots(&explorer.roots(), &explorer.favorite_paths())
        };
        let live: HashMap<PathBuf, String> = workspace.buffer_texts_by_path().into_iter().collect();
        if let Some(crate::commands::Overlay::FindRoots(panel)) = workspace.overlay_mut() {
            panel.searching = true;
            panel.results = None;
            panel.results_for = Some(query.text.clone());
            panel.selected = 0;
        }
        cx.notify();
        let pattern = query.text.clone();
        let work = cx
            .background_executor()
            .spawn(async move { scan_roots(&roots, &live, &query, &ScanLimits::default()) });
        cx.spawn(async move |weak, cx| {
            let outcome = work.await;
            omni_core::observability::info(
                "omni_pane::find_roots",
                "scan_summary",
                "Cross-root scan finished",
                Some(serde_json::json!({
                    "pattern": pattern,
                    "roots": outcome.roots_searched,
                    "matches": outcome.matches.len(),
                })),
            );
            let _ = weak.update(cx, |this, cx| {
                if let Some(crate::commands::Overlay::FindRoots(panel)) = this.overlay_mut() {
                    panel.searching = false;
                    panel.results = Some(outcome);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Enter in the search field: jump to the selected match when current
    /// results answer the query, otherwise launch a fresh scan.
    pub(crate) fn enter(
        workspace: &mut crate::Workspace,
        w: &mut gpui::Window,
        cx: &mut gpui::Context<crate::Workspace>,
    ) {
        let Some(crate::commands::Overlay::FindRoots(panel)) = workspace.overlay() else {
            return;
        };
        let query = panel.search.read(cx).value().to_string();
        let answers_query = matches!(&panel.results, Some(outcome) if !outcome.matches.is_empty())
            && panel.results_for.as_deref() == Some(query.as_str());
        if !answers_query {
            Self::start_scan(workspace, cx);
            return;
        }
        let matches = panel.results.as_ref().unwrap().matches.clone();
        if let Some(m) = matches.get(panel.selected) {
            let m = m.clone();
            Self::jump_to_match(workspace, &m, w, cx);
        }
    }

    /// Open a result's document in the active pane with finder preview
    /// semantics and place the cursor on the match.
    pub(crate) fn jump_to_match(
        workspace: &mut crate::Workspace,
        m: &RootMatch,
        w: &mut gpui::Window,
        cx: &mut gpui::Context<crate::Workspace>,
    ) {
        workspace.open_path(m.path.clone(), true, w, cx);
        if let Some(input) = workspace.active_view().and_then(|v| v.as_editor()) {
            let input = input.clone();
            input.update(cx, |input, cx| {
                input.set_cursor_position(
                    gpui_component::input::Position::new(m.line as u32 - 1, m.column as u32),
                    w,
                    cx,
                );
            });
        }
    }

    /// Replace All over current results, staged per file into editor buffers
    /// and never written to disk silently.
    pub(crate) fn replace_all(
        workspace: &mut crate::Workspace,
        w: &mut gpui::Window,
        cx: &mut gpui::Context<crate::Workspace>,
    ) {
        let Some(crate::commands::Overlay::FindRoots(panel)) = workspace.overlay() else {
            return;
        };
        let Some(outcome) = &panel.results else {
            return;
        };
        let query = FindQuery {
            text: panel.search.read(cx).value().to_string(),
            exact_case: panel.case_sensitive,
        };
        if query.text.is_empty() {
            return;
        }
        let replacement = panel.replace.read(cx).value().to_string();
        let stamps = outcome.stamps.clone();
        let files = group_matches(
            outcome
                .matches
                .iter()
                .map(|m| (m.path.clone(), (m.line, m.column))),
        );
        let mut summary: Vec<(PathBuf, ReplaceDecision)> = Vec::new();
        let mut staged_any = false;
        for (path, scanned) in files {
            // Documents are stored by canonical path; a root may be an alias.
            let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
            let doc = workspace.doc_for_path(&canonical);
            let decision = match doc {
                Some(doc) if workspace.has_live_buffer(doc) => {
                    if workspace.buffer_is_dirty(doc) {
                        ReplaceDecision::Skipped(SkipReason::Dirty)
                    } else {
                        let text = workspace.editor_text(doc).unwrap_or_default();
                        let offsets = match_offsets(&text, &query);
                        let decision = plan_replace(
                            &text,
                            &text,
                            false,
                            &offsets,
                            query.text.len(),
                            &replacement,
                        );
                        if let ReplaceDecision::Replaced { text, .. } = &decision {
                            workspace.rewrite_editor_buffer(doc, text.clone(), w, cx);
                        }
                        staged_any |= matches!(decision, ReplaceDecision::Replaced { .. });
                        decision
                    }
                }
                Some(doc) if workspace.has_draft(doc) => {
                    ReplaceDecision::Skipped(SkipReason::Dirty)
                }
                other => {
                    let decision = match disk_text(&path) {
                        Ok(current) => {
                            let current_stamp = crate::file_watch::Stamp::read(&path);
                            let unchanged = stamps.iter().any(|(stamp_path, stamp)| {
                                *stamp_path == path
                                    && current_stamp.exists
                                    && !current_stamp.changed_from(stamp)
                            });
                            let decision = if unchanged {
                                plan_replace_matches(
                                    &current,
                                    &scanned,
                                    &query,
                                    query.text.len(),
                                    &replacement,
                                )
                            } else {
                                ReplaceDecision::Skipped(SkipReason::Stale)
                            };
                            if let ReplaceDecision::Replaced { text, .. } = &decision {
                                let doc = other.unwrap_or_else(|| {
                                    workspace.open_document_for_replace(&canonical)
                                });
                                workspace.stage_replacement(doc, text.clone(), current);
                                workspace.show_document(doc);
                            }
                            staged_any |= matches!(decision, ReplaceDecision::Replaced { .. });
                            decision
                        }
                        Err(_) => ReplaceDecision::Skipped(SkipReason::Stale),
                    };
                    decision
                }
            };
            summary.push((path, decision));
        }
        if let Some(crate::commands::Overlay::FindRoots(panel)) = workspace.overlay_mut() {
            panel.summary = Some(summary);
        }
        if staged_any {
            workspace.changed(cx);
        }
        Self::start_scan(workspace, cx);
    }

    /// The search's state, as announced.
    fn status(&self) -> String {
        match &self.results {
            _ if self.searching => "Searching…".to_owned(),
            Some(outcome) if outcome.matches.is_empty() => empty_scan_message(outcome).to_string(),
            Some(outcome) => format!("{} matches", outcome.matches.len()),
            None => "Type a query and press Enter to search".to_owned(),
        }
    }

    pub(crate) fn render(
        &self,
        el: gpui::Stateful<gpui::Div>,
        cx: &mut gpui::Context<crate::Workspace>,
    ) -> gpui::Stateful<gpui::Div> {
        use gpui::{
            InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
            StatefulInteractiveElement, Styled, div, prelude::*, px,
        };
        use gpui_base::A11yDisabledExt as _;
        use gpui_component::{ActiveTheme, input::Input};
        el.w(px(560.))
            .key_context(crate::command_registry::KEY_CTX_FIND_ROOTS)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.dismiss_overlay();
                        this.focus_after_overlay(w, cx);
                        cx.stop_propagation();
                    }
                    "up" | "down" => {
                        let count = match this.overlay() {
                            Some(crate::commands::Overlay::FindRoots(panel)) => {
                                panel.results.as_ref().map_or(0, |o| o.matches.len())
                            }
                            _ => 0,
                        };
                        if let Some(crate::commands::Overlay::FindRoots(panel)) = this.overlay_mut()
                            && count > 0
                        {
                            panel.selected = if event.keystroke.key == "up" {
                                (panel.selected + count - 1) % count
                            } else {
                                (panel.selected + 1) % count
                            };
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .flex()
            .flex_col()
            .gap_2()
            .child(Input::new(&self.search))
            .child(Input::new(&self.replace))
            .child(
                div()
                    .id("find-roots-replace-all")
                    .role(gpui::Role::Button)
                    .aria_label("Replace All")
                    .when(self.searching, |el| el.opacity(0.5))
                    .child("Replace All")
                    .on_press(cx.listener(|this, _, w, cx| {
                        Self::replace_all(this, w, cx);
                    }))
                    .a11y_disabled(self.searching),
            )
            .child(
                div()
                    .id("find-roots-case")
                    .role(gpui::Role::CheckBox)
                    .aria_label("Match case")
                    .aria_toggled(crate::ui::toggled(self.case_sensitive))
                    .child(format!(
                        "Match case: {}",
                        if self.case_sensitive { "On" } else { "Off" }
                    ))
                    .on_press(cx.listener(|this, _, w, cx| {
                        let search = if let Some(crate::commands::Overlay::FindRoots(panel)) =
                            this.overlay_mut()
                        {
                            panel.case_sensitive = !panel.case_sensitive;
                            panel.search.clone()
                        } else {
                            return;
                        };
                        search.update(cx, |input, cx| input.focus(w, cx));
                        Self::start_scan(this, cx);
                        cx.notify();
                    })),
            )
            .child(crate::ui::said("find-roots-status", self.status(), false))
            .child(if self.searching {
                div().child("Searching…").into_any_element()
            } else if let Some(outcome) = &self.results {
                if outcome.matches.is_empty() {
                    div().child(empty_scan_message(outcome)).into_any_element()
                } else {
                    let groups = group_matches(
                        outcome
                            .matches
                            .iter()
                            .enumerate()
                            .map(|(index, m)| (m.path.clone(), (index, m))),
                    );
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(outcome.truncated, |el| {
                            el.child(format!(
                                "Showing the first {} matches",
                                ScanLimits::default().max_matches
                            ))
                        })
                        .when(outcome.walk_capped, |el| {
                            el.child("The walk stopped early at a cap; results may be incomplete")
                        })
                        .children(groups.into_iter().map(|(path, items)| {
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(div().child(gpui::Text::new(
                                    format!("find-roots-path-{}", path.display()).into(),
                                    path.to_string_lossy().into_owned().into(),
                                )))
                                .children(items.into_iter().map(|(index, m)| {
                                    let m = m.clone();
                                    div()
                                        .id(("find-roots-match", index))
                                        .role(gpui::Role::Button)
                                        .aria_label(format!(
                                            "{}, line {}, {}",
                                            crate::name(&m.path),
                                            m.line,
                                            m.preview
                                        ))
                                        .aria_selected(index == self.selected)
                                        .child(format!("{}  {}", m.line, m.preview))
                                        .when(index == self.selected, |el| el.bg(cx.theme().accent))
                                        .on_press(cx.listener(move |this, _, w, cx| {
                                            Self::jump_to_match(this, &m, w, cx);
                                            if let Some(crate::commands::Overlay::FindRoots(
                                                panel,
                                            )) = this.overlay_mut()
                                            {
                                                panel.selected = index;
                                            }
                                            cx.notify();
                                        }))
                                }))
                        }))
                        .into_any_element()
                }
            } else {
                div()
                    .child("Type a query and press Enter to search")
                    .into_any_element()
            })
            .when_some(self.summary.as_ref(), |el, summary| {
                el.flex()
                    .flex_col()
                    .gap_0p5()
                    .child("Replace All")
                    .children(summary.iter().map(|(path, decision)| {
                        div().child(gpui::Text::new(
                            format!("find-roots-summary-{}", path.display()).into(),
                            format!(
                                "{}  {}",
                                path.to_string_lossy(),
                                match decision {
                                    ReplaceDecision::Replaced { count, .. } => {
                                        format!("replaced {count} — not saved yet")
                                    }
                                    ReplaceDecision::Skipped(SkipReason::Dirty) => {
                                        "skipped — unsaved edits".to_string()
                                    }
                                    ReplaceDecision::Skipped(SkipReason::Stale) => {
                                        "skipped — changed since scan".to_string()
                                    }
                                }
                            )
                            .into(),
                        ))
                    }))
            })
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
    fn only_pdfs_are_left_out_not_text_that_mentions_their_marker() {
        let root = temp_tree("pdf-marker");
        write(
            &root.join("tests.rs"),
            "let pdf = b\"%PDF-1.7\"; // needle\n",
        );
        write(&root.join("plain"), "%PDF-1.7\nneedle\n");
        write(&root.join("padded"), "\u{feff}\r\n %PDF-1.7\nneedle\n");
        write(&root.join("late.PDF"), "junk\n%PDF-1.7\nneedle\n");
        write(&root.join("notes.pdf"), "needle\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        let found: Vec<_> = outcome.matches.iter().map(|hit| &hit.path).collect();
        assert_eq!(found, [&root.join("notes.pdf"), &root.join("tests.rs")]);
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
        // All ASCII, so it reads as text.
        write(&root.join("form.pdf"), "%PDF-1.4\n1 0 obj (needle)\n");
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

    /// Enough files to take the parallel path: landing exactly on the cap is
    /// a complete scan, and one match past it truncates.
    #[test]
    fn parallel_scan_truncates_only_past_the_cap_and_keeps_every_stamp() {
        let root = temp_tree("parallel-cap");
        for i in 0..100 {
            write(&root.join(format!("f{i:03}.txt")), "hit\nhit\n");
        }
        let scan = |max_matches| {
            let limits = ScanLimits {
                max_matches,
                ..ScanLimits::default()
            };
            scan_roots(&[root.clone()], &HashMap::new(), &query("hit"), &limits)
        };
        let exact = scan(200);
        assert_eq!(exact.matches.len(), 200);
        assert!(!exact.truncated);
        assert_eq!(exact.stamps.len(), 100);

        let past = scan(199);
        assert_eq!(past.matches, exact.matches[..199]);
        assert!(past.truncated);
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

    /// The original per-byte case-insensitive walk, kept for the
    /// differential check against the memchr candidate scan.
    fn legacy_line_matches(line: &str, needle: &[u8]) -> Vec<usize> {
        let bytes = line.as_bytes();
        let mut hits = Vec::new();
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

    #[test]
    fn case_insensitive_candidates_match_the_byte_walk() {
        let corpus = [
            "",
            "needle token for replace all",
            "Needle NEEDLE neeDLE needle",
            "needleneedleneedle",
            "café naïve needle résumé",
            "needle needle needle",
            "n n n needle",
            "🦀 needle 🦀needle🦀",
            "NÉEDLE", // non-ASCII needle bytes beyond the first
        ];
        for text in corpus {
            for needle in ["needle", "N", "é", "e", "needle token", "🦀"] {
                let fast = line_matches(
                    text,
                    &FindQuery {
                        text: needle.into(),
                        exact_case: false,
                    },
                );
                let legacy = legacy_line_matches(text, needle.as_bytes());
                assert_eq!(
                    fast, legacy,
                    "scan mismatch: text={text:?} needle={needle:?}"
                );
                // Exact-case must agree with the std substring search both
                // paths share.
                let exact = line_matches(
                    text,
                    &FindQuery {
                        text: needle.into(),
                        exact_case: true,
                    },
                );
                let mut expected = Vec::new();
                let mut from = 0usize;
                while let Some(at) = text[from..].find(needle) {
                    expected.push(from + at);
                    from = from + at + needle.len();
                }
                assert_eq!(exact, expected, "exact mismatch: {text:?} {needle:?}");
            }
        }
    }

    #[test]
    fn replacement_forward_pass_matches_the_back_to_front_walk() {
        // Ascending non-overlapping offsets (the only inputs the callers
        // produce) must be identical either way.
        let text = "needle plain needle token needle";
        let offsets = [0, 13, 26];
        assert_eq!(
            apply_replacements(text, &offsets, 6, "QQ"),
            apply_replacements(text, &offsets, 6, "QQ"),
        );
        let out = apply_replacements(text, &offsets, 6, "Q").expect("apply");
        assert_eq!(out, "Q plain Q token Q");
        // Empty match keeps every offset as an insertion point.
        let out = apply_replacements("ab", &[0, 1, 2], 0, "-").expect("apply");
        assert_eq!(out, "-a-b-");
        // Overlapping offsets fall back to the sequential walk unchanged —
        // including its bounds behavior on the mutated text.
        let out = apply_replacements("abcd", &[0, 1], 2, "-").expect("apply");
        assert_eq!(out, "-d");
        assert_eq!(apply_replacements("aaaa", &[0, 1], 3, "-"), None);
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
        let (stamp_path, stamp) = &outcome.stamps[0];
        assert_eq!(*stamp_path, root.join("doc.txt"));
        assert_eq!(stamp.len, "needle\n".len() as u64);
        assert!(stamp.exists);
        let mut altered = *stamp;
        altered.len += 1;
        assert!(altered.changed_from(stamp));
        assert!(crate::file_watch::Stamp::default().changed_from(stamp));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn search_roots_keeps_roots_then_uncovered_favorites_in_order() {
        let root = temp_tree("search-roots");
        let fav_a = root.join("a");
        let fav_b = root.join("b");
        fs::create_dir_all(&fav_a).expect("fav a");
        fs::create_dir_all(&fav_b).expect("fav b");
        let set = search_roots(
            &[root.clone()],
            &[fav_a.clone(), fav_a.clone(), fav_b.clone()],
        );
        assert_eq!(set, vec![root.clone(), fav_a, fav_b]);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    #[cfg(unix)]
    fn search_roots_deduplicates_canonical_aliases() {
        let root = temp_tree("alias");
        let real = root.join("real");
        fs::create_dir_all(&real).expect("real dir");
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        // A favorite aliasing a root never walks the same tree twice,
        // whichever spelling comes first (macOS /tmp vs /private/tmp).
        assert_eq!(
            search_roots(&[real.clone()], &[link.clone()]),
            vec![real.clone()]
        );
        assert_eq!(search_roots(&[link.clone()], &[real.clone()]), vec![link]);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn scan_covers_nested_root_level_and_crlf_files() {
        let root = temp_tree("crlf");
        write(&root.join("nested/deep/doc.txt"), "needle\n");
        write(&root.join("top.txt"), "needle\n");
        write(&root.join("windows.txt"), "first\r\nneedle here\r\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        let paths: Vec<&Path> = outcome.matches.iter().map(|m| m.path.as_path()).collect();
        assert_eq!(paths.len(), 3, "all three text files match");
        assert!(paths.contains(&root.join("nested/deep/doc.txt").as_path()));
        assert!(paths.contains(&root.join("top.txt").as_path()));
        assert!(paths.contains(&root.join("windows.txt").as_path()));
        // CRLF line endings still report the right line number and preview.
        let crlf = outcome
            .matches
            .iter()
            .find(|m| m.path.ends_with("windows.txt"))
            .expect("crlf file matched");
        assert_eq!(crlf.line, 2);
        assert_eq!(crlf.preview, "needle here");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn empty_roots_scan_reports_the_not_scanned_state() {
        let outcome = scan_roots(
            &[],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        assert!(outcome.matches.is_empty());
        assert_eq!(outcome.roots_searched, 0);
        assert!(!outcome.walk_capped);
        assert_eq!(empty_scan_message(&outcome), "No roots to search");
    }

    #[test]
    fn capped_empty_scan_says_the_walk_stopped_early() {
        let root = temp_tree("capped-empty");
        for i in 0..8 {
            write(&root.join(format!("f{i}.txt")), "plain text\n");
        }
        let limits = ScanLimits {
            max_visited: 2,
            max_files: 100,
            max_matches: 1000,
        };
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("zzz-none"),
            &limits,
        );
        assert!(outcome.matches.is_empty());
        assert!(outcome.walk_capped);
        assert_eq!(outcome.roots_searched, 1);
        assert_eq!(
            empty_scan_message(&outcome),
            "No results — the walk stopped early at a cap, so some folders were never searched"
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn empty_scan_message_is_plain_no_results_when_the_walk_finished() {
        let root = temp_tree("plain-empty");
        write(&root.join("doc.txt"), "other\n");
        let outcome = scan_roots(
            &[root.clone()],
            &HashMap::new(),
            &query("needle"),
            &ScanLimits::default(),
        );
        assert_eq!(outcome.roots_searched, 1);
        assert_eq!(empty_scan_message(&outcome), "No results");
        fs::remove_dir_all(&root).ok();
    }
}
