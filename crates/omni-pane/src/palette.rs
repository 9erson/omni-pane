//! Palette model and overlay: query state, mode enum, fuzzy matching,
//! keyboard semantics (`set_query`/`handle_key`), and overlay rendering.

use crate::text_input::SetText as _;
use std::path::PathBuf;

/// The palette's mode. Prefix characters (`@`, `:`, `/`) switch modes at
/// the parse seam; MoveToPane is seeded by the Move Tab command, Files by
/// Find Workspace File, and Intervals and Parts by Transpose Score and
/// Extract Part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[allow(dead_code)]
pub enum PaletteMode {
    #[default]
    Commands,
    MoveToPane,
    Tabs,
    Lines,
    Files,
    /// How far to transpose the active score.
    Intervals,
    /// Which part to take out of the active score.
    Parts,
}

/// What the input starts with in [`PaletteMode::Intervals`].
pub(crate) const TRANSPOSE_PROMPT: &str = "transpose score ";
/// What the input starts with in [`PaletteMode::Parts`].
pub(crate) const PART_PROMPT: &str = "extract part ";

/// The keyboard outcome of one keystroke in the palette, decided by the
/// model and applied by the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum KeyOutcome {
    /// Nothing to do.
    None,
    /// Move the selection up or down by the given signed step (wraps
    /// modulo the visible match count).
    Move(i32),
    /// Execute the selected entry (Enter).
    Execute,
    /// In a mode a command opened: clear the query and return to Commands.
    ClearQuery,
    /// Otherwise close the palette.
    Close,
}

/// The palette model: query text, selection index and mode.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Palette {
    pub query: String,
    pub selected: usize,
    pub mode: PaletteMode,
}

/// The single case-insensitive subsequence fuzzy matcher: every query
/// character must appear in the name in order.
pub fn fuzzy_matches(name: &str, query: &str) -> bool {
    let lower = name.to_lowercase();
    let mut chars = lower.chars();
    query.to_lowercase().chars().all(|c| chars.any(|n| n == c))
}

impl PaletteMode {
    /// What the dialog and its field are called.
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Commands => "Commands",
            Self::MoveToPane => "Move Tab to Pane",
            Self::Tabs => "Open Tabs",
            Self::Lines => "Go to Line",
            Self::Files => "Find Workspace File",
            Self::Intervals => "Transpose Score",
            Self::Parts => "Extract Part",
        }
    }

    /// What an empty result list says.
    const fn empty(self) -> &'static str {
        match self {
            Self::Commands => "No matching commands",
            Self::MoveToPane => "No matching panes",
            Self::Tabs => "No matching tabs",
            Self::Lines => "Type a line number",
            Self::Files => "No matching files",
            Self::Intervals => "No matching intervals",
            Self::Parts => "No matching parts",
        }
    }
}

impl Palette {
    /// Open a fresh palette in the given mode; Commands is the default.
    pub fn open(mode: PaletteMode) -> Self {
        Self {
            query: String::new(),
            selected: 0,
            mode,
        }
    }

    /// Seed the query text (e.g. the "move to pane " prompt or the `/`
    /// pre-seed of Find Workspace File) and reset to that mode's start.
    #[cfg(test)]
    pub fn seed(&mut self, mode: PaletteMode, query: &str) {
        self.mode = mode;
        self.query = query.to_owned();
        self.selected = 0;
    }

    /// Sync the palette state machine from the input box text: leading mode
    /// prefixes (`"move to pane "`, `@`, `:`, `/`) select the mode and the
    /// remainder becomes the match query; resets selection to row 0.
    pub fn set_query(&mut self, value: &str) {
        const MOVE_PROMPT: &str = "move to pane ";
        if let Some(rest) = value.strip_prefix(MOVE_PROMPT) {
            self.mode = PaletteMode::MoveToPane;
            self.query = rest.to_owned();
        } else if let Some(rest) = value.strip_prefix(TRANSPOSE_PROMPT) {
            self.mode = PaletteMode::Intervals;
            self.query = rest.to_owned();
        } else if let Some(rest) = value.strip_prefix(PART_PROMPT) {
            self.mode = PaletteMode::Parts;
            self.query = rest.to_owned();
        } else if let Some(rest) = value.strip_prefix('@') {
            self.mode = PaletteMode::Tabs;
            self.query = rest.to_owned();
        } else if let Some(rest) = value.strip_prefix(':') {
            self.mode = PaletteMode::Lines;
            self.query = rest.to_owned();
        } else if let Some(rest) = value.strip_prefix('/') {
            self.mode = PaletteMode::Files;
            self.query = rest.to_owned();
        } else {
            self.mode = PaletteMode::Commands;
            self.query = value.to_owned();
        }
        self.selected = 0;
    }

    /// The query text for candidate matching in the current mode.
    pub fn match_query(&self) -> &str {
        &self.query
    }

    /// Unified keyboard handler for the palette overlay. In the
    /// modes a command opened, Escape always backs out to `Commands` (even with an empty query).
    pub fn handle_key(&mut self, key: &str, match_count: usize) -> KeyOutcome {
        match key {
            "escape" => {
                if matches!(
                    self.mode,
                    PaletteMode::MoveToPane | PaletteMode::Intervals | PaletteMode::Parts
                ) {
                    self.query.clear();
                    self.mode = PaletteMode::Commands;
                    self.selected = 0;
                    KeyOutcome::ClearQuery
                } else {
                    KeyOutcome::Close
                }
            }
            "up" => {
                if match_count > 0 {
                    self.selected = (self.selected + match_count - 1) % match_count;
                    KeyOutcome::Move(-1)
                } else {
                    KeyOutcome::None
                }
            }
            "down" => {
                if match_count > 0 {
                    self.selected = (self.selected + 1) % match_count;
                    KeyOutcome::Move(1)
                } else {
                    KeyOutcome::None
                }
            }
            "enter" => KeyOutcome::Execute,
            _ => KeyOutcome::None,
        }
    }
}

/// Per-window, in-memory most-recent-first record of executed palette
/// commands. Front is the most recent; entries dedupe by moving to the
/// front; bounded at fifty; never persisted — a fresh window or relaunch
/// ranks from static order again.
#[derive(Default)]
pub struct CommandMru {
    entries: Vec<String>,
}

impl CommandMru {
    /// The bound on remembered commands.
    const CAP: usize = 50;

    /// Record an executed palette row: move-to-front dedupe, capped.
    pub fn record(&mut self, name: &str) {
        self.entries.retain(|entry| entry != name);
        self.entries.insert(0, name.to_owned());
        self.entries.truncate(Self::CAP);
    }

    /// Recency rank of a command name: 0 is most recent.
    pub fn rank(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|entry| entry == name)
    }
}

/// The ranking tier of a matched name: 0 the query prefixes the whole
/// name, 1 it prefixes a word inside the name. Recency and static order
/// are applied by the caller as tie-breakers, not name properties.
fn name_tier(name: &str, query: &str) -> u8 {
    let name_lower = name.to_lowercase();
    if name_lower.starts_with(query) {
        return 0;
    }
    let word_prefixed = name_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.starts_with(query));
    if word_prefixed { 1 } else { u8::MAX }
}

/// The ranking tier of a matched path. People type file names, so any match in
/// the name comes before a match that needs the folders: 0 the whole name, 1
/// its start, 2 a word in it, 3 a run of it, 4 its letters in order; then 5 a
/// run of the path and 6 its letters in order.
fn path_tier(path: &str, query: &str) -> u8 {
    let path = path.to_lowercase();
    let name = path.rsplit('/').next().unwrap_or(&path);
    if name == query {
        0
    } else if name_tier(name, query) <= 1 {
        1 + name_tier(name, query)
    } else if name.contains(query) {
        3
    } else if fuzzy_matches(name, query) {
        4
    } else if path.contains(query) {
        5
    } else {
        6
    }
}

/// [`rank_matched`] for file paths, best file name first.
pub fn rank_paths<T: Copy>(
    query: &str,
    candidates: impl Iterator<Item = (impl Into<String>, T)>,
    recency: &impl Fn(&str) -> Option<usize>,
) -> Vec<(String, T)> {
    rank_by(path_tier, query, candidates, recency)
}

/// One scoring path for every mode that ranks display names: filter with
/// the shared case-insensitive subsequence matcher (ranking never widens
/// what matches), then order candidates in weighted tiers — prefix >
/// word-boundary > recently used > static — each candidate ranking in its
/// strongest tier. Within the prefix and word-boundary tiers ties break by
/// recency then static order; the recency tier orders most-recent-first.
/// An empty query prefixes every name, so all candidates land in the
/// first tier and recently used commands lead. `recency` reports a
/// candidate's recency rank (0 most recent) — the command MRU's ranks for
/// Commands mode, the session recents position for Files mode.
pub fn rank_matched<T: Copy>(
    query: &str,
    candidates: impl Iterator<Item = (impl Into<String>, T)>,
    recency: &impl Fn(&str) -> Option<usize>,
) -> Vec<(String, T)> {
    rank_by(name_tier, query, candidates, recency)
}

fn rank_by<T: Copy>(
    tier: fn(&str, &str) -> u8,
    query: &str,
    candidates: impl Iterator<Item = (impl Into<String>, T)>,
    recency: &impl Fn(&str) -> Option<usize>,
) -> Vec<(String, T)> {
    let query_lower = query.to_lowercase();
    let mut scored: Vec<(u8, Option<usize>, usize, String, T)> = candidates
        .enumerate()
        .map(|(static_index, (name, payload))| (static_index, name.into(), payload))
        .filter(|(_, name, _)| fuzzy_matches(name, query))
        .map(|(static_index, name, payload)| {
            let tier = tier(&name, &query_lower);
            (tier, recency(&name), static_index, name, payload)
        })
        .collect();
    scored.sort_by_key(|(tier, rank, static_index, _, _)| {
        (*tier, rank.unwrap_or(usize::MAX), *static_index)
    });
    scored
        .into_iter()
        .map(|(_, _, _, name, payload)| (name, payload))
        .collect()
}

/// The find-file candidate assembly: session recents whose paths still
/// exist lead in recency order, then walked workspace files not already
/// present follow in their existing sorted order. Deleted recents are
/// skipped here without mutating the stored list; folder entries are
/// valid candidates. With no Explorer roots the walked list is empty and
/// recents still lead — the fresh-window dead end is gone. Dedup is a
/// hash set, not a pairwise scan: the walked list reaches the
/// `max_files` cap (10,000), and a quadratic scan there costs hundreds
/// of milliseconds on the main thread while the palette waits to paint.
pub fn files_candidates(recents: &[PathBuf], walked: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(recents.len() + walked.len());
    let mut seen: std::collections::HashSet<&PathBuf> =
        std::collections::HashSet::with_capacity(recents.len() + walked.len());
    for path in recents {
        if path.exists() && seen.insert(path) {
            out.push(path.clone());
        }
    }
    for path in walked {
        if seen.insert(path) {
            out.push(path.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mru_records_with_move_to_front_dedupe_and_cap() {
        let mut mru = CommandMru::default();
        assert!(mru.entries.is_empty());
        mru.record("Save");
        mru.record("Quit");
        mru.record("Save");
        // "Save" moved to the front; "Quit" stays second, never duplicated.
        assert_eq!(mru.rank("Save"), Some(0));
        assert_eq!(mru.rank("Quit"), Some(1));
        assert_eq!(mru.entries.len(), 2);
        for i in 0..(CommandMru::CAP + 10) {
            mru.record(&format!("command {i}"));
        }
        assert_eq!(mru.entries.len(), CommandMru::CAP);
        // The oldest entries fell off the back; the newest leads.
        assert_eq!(mru.rank("Quit"), None);
        assert_eq!(mru.rank("command 9"), None);
        assert_eq!(mru.rank("command 59"), Some(0));
        assert_eq!(mru.rank("command 10"), Some(CommandMru::CAP - 1));
    }

    #[test]
    fn ranking_orders_prefix_word_recency_then_static() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        struct Payload(usize);
        let candidates = [
            ("Seek Audio Forward", Payload(0)),
            ("Format JSON", Payload(1)),
            ("Save", Payload(2)),
            ("Save As", Payload(3)),
        ];
        // "sa": prefix tier — "Save" and "Save As" start with it; "Seek
        // Audio Forward" matches only as a subsequence (static tail);
        // "Format JSON" has no 's' at all.
        let ranked = rank_matched("sa", candidates.iter().map(|(n, p)| (*n, *p)), &(|_| None));
        assert_eq!(
            ranked,
            vec![
                ("Save".to_owned(), Payload(2)),
                ("Save As".to_owned(), Payload(3)),
                ("Seek Audio Forward".to_owned(), Payload(0)),
            ]
        );

        // Word-boundary tier: "for" prefixes "Format JSON" (tier 0);
        // "Seek Audio Forward" prefixes at the word "Forward" (tier 1) and
        // lands behind despite being first in static order.
        let ranked = rank_matched("for", candidates.iter().map(|(n, p)| (*n, *p)), &(|_| None));
        assert_eq!(ranked[0], ("Format JSON".to_owned(), Payload(1)));
        assert_eq!(ranked[1], ("Seek Audio Forward".to_owned(), Payload(0)));

        // Recency tier: "fo" with "Seek Audio Forward" just used — it stays
        // in its word tier but... no: it still ranks in its STRONGEST tier
        // (word-boundary), with recency only breaking ties. A candidate in
        // no name tier but in the MRU ranks in the recency tier. "je" only
        // matches "Format JSON" as a subsequence (j...e); recently used it
        // leads over a merely-recency candidate is impossible here, so pin
        // the recency tier with a fresh candidate set.
        let mru = {
            let mut mru = CommandMru::default();
            mru.record("Seek Audio Forward");
            mru
        };
        let ranked = rank_matched(
            "fo",
            candidates.iter().map(|(n, p)| (*n, *p)),
            &|name: &str| mru.rank(name),
        );
        assert_eq!(
            ranked,
            vec![
                ("Format JSON".to_owned(), Payload(1)),
                ("Seek Audio Forward".to_owned(), Payload(0)),
            ]
        );
    }

    #[test]
    fn recency_tier_catches_subsequence_matches_recently_used() {
        // "at" matches both candidates only as subsequences (never a
        // prefix or word prefix). Without recency, static order rules;
        // with "Format JSON" just used, it leads via the recency tier.
        #[derive(Clone, Copy, PartialEq, Debug)]
        struct Payload(usize);
        let candidates = [
            ("Validate a Long Thing", Payload(0)),
            ("Format JSON", Payload(1)),
        ];
        let static_first =
            rank_matched("at", candidates.iter().map(|(n, p)| (*n, *p)), &(|_| None));
        assert_eq!(
            static_first,
            vec![
                ("Validate a Long Thing".to_owned(), Payload(0)),
                ("Format JSON".to_owned(), Payload(1)),
            ]
        );
        let mut mru = CommandMru::default();
        mru.record("Format JSON");
        let ranked = rank_matched(
            "at",
            candidates.iter().map(|(n, p)| (*n, *p)),
            &|name: &str| mru.rank(name),
        );
        assert_eq!(
            ranked,
            vec![
                ("Format JSON".to_owned(), Payload(1)),
                ("Validate a Long Thing".to_owned(), Payload(0)),
            ]
        );
        // "ao": both still subsequence-match; recency keeps the MRU entry
        // first within the recency tier.
        let ranked = rank_matched(
            "ao",
            candidates.iter().map(|(n, p)| (*n, *p)),
            &|name: &str| mru.rank(name),
        );
        assert_eq!(
            ranked,
            vec![
                ("Format JSON".to_owned(), Payload(1)),
                ("Validate a Long Thing".to_owned(), Payload(0)),
            ]
        );
    }

    #[test]
    fn empty_query_puts_everything_in_the_prefix_tier_by_recency_then_static() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        struct Payload(usize);
        let candidates = [
            ("Alpha", Payload(0)),
            ("Beta", Payload(1)),
            ("Gamma", Payload(2)),
        ];
        let mut mru = CommandMru::default();
        mru.record("Gamma");
        let ranked = rank_matched(
            "",
            candidates.iter().map(|(n, p)| (*n, *p)),
            &|name: &str| mru.rank(name),
        );
        assert_eq!(
            ranked,
            vec![
                ("Gamma".to_owned(), Payload(2)),
                ("Alpha".to_owned(), Payload(0)),
                ("Beta".to_owned(), Payload(1)),
            ]
        );
    }

    #[test]
    fn a_file_name_match_beats_a_path_match() {
        let paths = [
            // Matches only with the letters of its folders.
            "/work/notes/aab-trash.txt",
            "/work/old-notes.txt",
            "/work/notes.txt.bak",
            "/work/Notes.txt",
        ];
        let ranked = |query: &str, recent: Option<&str>| -> Vec<String> {
            let recency = |name: &str| (Some(name) == recent).then_some(0);
            rank_paths(query, paths.iter().map(|p| (*p, ())), &recency)
                .into_iter()
                .map(|(path, ())| path)
                .collect()
        };
        let expected = [paths[3], paths[2], paths[1], paths[0]];
        assert_eq!(ranked("notes.txt", None), expected);
        assert_eq!(
            ranked("notes.txt", Some(paths[0])),
            expected,
            "opening a file lately does not outweigh its name"
        );
        assert_eq!(
            ranked("", Some(paths[2]))[0],
            paths[2],
            "recents lead before anything is typed"
        );
        assert_eq!(ranked("work/notes.txt", None)[0], paths[2]);
    }

    #[test]
    fn ranking_is_case_insensitive_and_never_widens_matches() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        struct Payload(usize);
        let candidates = [("Save As", Payload(0))];
        // Uppercase query still hits the prefix tier.
        let ranked = rank_matched("SA", candidates.iter().map(|(n, p)| (*n, *p)), &(|_| None));
        assert_eq!(ranked, vec![("Save As".to_owned(), Payload(0))]);
        // A query matching nothing yields an empty list.
        let ranked = rank_matched("zzz", candidates.iter().map(|(n, p)| (*n, *p)), &(|_| None));
        assert!(ranked.is_empty());
    }

    #[test]
    fn files_candidates_lead_with_live_recents_and_merge_walked_deduped() {
        let dir = std::env::temp_dir().join("omni-palette-files-candidates");
        std::fs::create_dir_all(&dir).unwrap();
        let recent_file = dir.join("recent.md");
        std::fs::write(&recent_file, "x").unwrap();
        let folder = dir.join("a-folder");
        std::fs::create_dir_all(&folder).unwrap();
        let walked = vec![recent_file.clone(), dir.join("walked.rs"), folder.clone()];

        // Recents lead (recency order), walked dedupes behind in its own
        // order; the folder entry is a valid candidate.
        let candidates = files_candidates(&[recent_file.clone(), folder.clone()], &walked);
        assert_eq!(
            candidates,
            vec![recent_file.clone(), folder.clone(), dir.join("walked.rs")]
        );

        // Dead-end pin: with no walked files at all (no Explorer roots),
        // live recents still list.
        assert_eq!(
            files_candidates(&[recent_file.clone()], &[]),
            vec![recent_file.clone()]
        );

        // Deleted recents are skipped at candidate build time; the stored
        // list is the caller's business and is never mutated here.
        let missing = dir.join("deleted.md");
        let candidates = files_candidates(&[missing, recent_file.clone()], &[]);
        assert_eq!(candidates, vec![recent_file.clone()]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn opens_in_each_mode() {
        assert_eq!(
            Palette::open(PaletteMode::Commands).mode,
            PaletteMode::Commands
        );
        assert_eq!(Palette::open(PaletteMode::Files).mode, PaletteMode::Files);
        let mut p = Palette::default();
        p.seed(PaletteMode::MoveToPane, "move to pane ");
        assert_eq!(p.mode, PaletteMode::MoveToPane);
        assert_eq!(p.query, "move to pane ");
        let mut p = Palette::default();
        p.seed(PaletteMode::Files, "/");
        assert_eq!(p.mode, PaletteMode::Files);
        assert_eq!(p.query, "/");
    }

    #[test]
    fn set_query_switches_modes_and_syncs_query() {
        let mut p = Palette::open(PaletteMode::Commands);
        p.set_query("@");
        assert_eq!(p.mode, PaletteMode::Tabs);
        assert_eq!(p.match_query(), "");
        p.set_query("@a");
        assert_eq!(p.mode, PaletteMode::Tabs);
        assert_eq!(p.match_query(), "a");
        // A prefix character mid-query is an ordinary character.
        p.set_query("@a@");
        assert_eq!(p.mode, PaletteMode::Tabs);
        assert_eq!(p.match_query(), "a@");
        p.set_query("/src/main.rs");
        assert_eq!(p.mode, PaletteMode::Files);
        assert_eq!(p.match_query(), "src/main.rs");
        p.set_query(":42");
        assert_eq!(p.mode, PaletteMode::Lines);
        assert_eq!(p.match_query(), "42");
        p.set_query("move to pane 2");
        assert_eq!(p.mode, PaletteMode::MoveToPane);
        assert_eq!(p.match_query(), "2");
        p.set_query("transpose score g");
        assert_eq!((p.mode, p.match_query()), (PaletteMode::Intervals, "g"));
        p.set_query("extract part alto");
        assert_eq!((p.mode, p.match_query()), (PaletteMode::Parts, "alto"));
        assert_eq!(p.handle_key("escape", 1), KeyOutcome::ClearQuery);
        assert_eq!(p.mode, PaletteMode::Commands);
        p.set_query("zoom");
        assert_eq!(p.mode, PaletteMode::Commands);
        assert_eq!(p.match_query(), "zoom");
    }

    #[test]
    fn esc_in_move_to_pane_clears_query_and_returns_to_commands() {
        // Non-empty query.
        let mut p = Palette::open(PaletteMode::Commands);
        p.set_query("move to pane 2");
        assert_eq!(
            p.handle_key("escape", 3),
            KeyOutcome::ClearQuery,
            "Esc in MoveToPane clears the query"
        );
        assert_eq!(p.mode, PaletteMode::Commands);
        assert_eq!(p.match_query(), "");

        // Empty query also resets to Commands (matching production).
        p.set_query("move to pane ");
        assert_eq!(p.match_query(), "");
        assert_eq!(p.handle_key("escape", 2), KeyOutcome::ClearQuery);
        assert_eq!(p.mode, PaletteMode::Commands);
    }

    #[test]
    fn esc_otherwise_closes() {
        let mut p = Palette::open(PaletteMode::Commands);
        p.set_query("zoom");
        assert_eq!(p.handle_key("escape", 2), KeyOutcome::Close);
    }

    #[test]
    fn fuzzy_matching_is_case_insensitive_subsequence() {
        assert!(fuzzy_matches("Zoom to Fit", "zoomfit"));
        assert!(fuzzy_matches("Zoom to Fit", "ZTF"));
        assert!(fuzzy_matches("Find & Replace Across Roots", "findroots"));
        assert!(!fuzzy_matches("Zoom to Fit", "fitz"), "order must hold");
        assert!(!fuzzy_matches("Zoom to Fit", "qx"));
        // Order preserved: subsequence, not substring.
        assert!(fuzzy_matches("Pan Image Up", "piup"));
    }

    #[test]
    fn up_and_down_wrap_modulo_the_match_count() {
        let mut p = Palette::open(PaletteMode::Commands);
        p.selected = 0;
        assert_eq!(p.handle_key("up", 3), KeyOutcome::Move(-1));
        assert_eq!(p.selected, 2, "up from 0 wraps to the last row");
        p.selected = 2;
        assert_eq!(p.handle_key("down", 3), KeyOutcome::Move(1));
        assert_eq!(p.selected, 0, "down from the last row wraps to the first");
        // Zero visible matches: no movement.
        assert_eq!(p.handle_key("down", 0), KeyOutcome::None);
    }

    #[test]
    fn enter_executes() {
        let mut p = Palette::open(PaletteMode::Commands);
        assert_eq!(p.handle_key("enter", 5), KeyOutcome::Execute);
    }
}

/// The palette overlay's presentation and input layer, driven by the unified
/// `Palette` state machine (`set_query` on input change, `handle_key` on
/// keydown).
pub(crate) fn render_overlay_palette(
    this: &crate::Workspace,
    overlay: &crate::commands::Overlay,
    w: &gpui::Window,
    cx: &mut gpui::Context<crate::Workspace>,
) -> gpui::AnyElement {
    use gpui::{KeyDownEvent, Role, SharedString, div, prelude::*, px};
    use gpui_component::{ActiveTheme, input::Input};
    let crate::commands::Overlay::Palette { input, palette, .. } = overlay else {
        return div().into_any_element();
    };
    let selected = palette.selected;
    let matches = this.palette_matches(w, cx);
    let count = matches.len();
    let names: Vec<SharedString> = matches
        .iter()
        .map(|(name, command)| crate::commands::shortcut_label(name, *command, w).into())
        .collect();
    // The field keeps focus, and GPUI lets only an element inside the focused
    // one claim it, so the highlighted result is announced instead.
    let highlighted = names.get(selected).map_or_else(String::new, |name| {
        format!("{name}, {} of {count}", selected + 1)
    });
    div()
        .w(px(400.))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
            let key = event.keystroke.key.as_str();
            let count = if matches!(key, "up" | "down") {
                this.palette_matches(w, cx).len()
            } else {
                0
            };
            let outcome = match this.overlay_mut() {
                Some(crate::commands::Overlay::Palette { palette, .. }) => {
                    palette.handle_key(key, count)
                }
                _ => return,
            };
            match outcome {
                KeyOutcome::ClearQuery => {
                    if let Some(crate::commands::Overlay::Palette { input, .. }) = this.overlay() {
                        let input = input.clone();
                        input.update(cx, |input, cx| input.set_text("", w, cx));
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                KeyOutcome::Close => {
                    this.dismiss_overlay();
                    this.focus_after_overlay(w, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
                KeyOutcome::Move(_) => {
                    cx.stop_propagation();
                    cx.notify();
                }
                KeyOutcome::Execute | KeyOutcome::None => {}
            }
        }))
        .child(Input::new(input).aria_label(palette.mode.title()))
        .child(crate::ui::said("palette-highlighted", highlighted, false))
        .child(crate::ui::said(
            "palette-count",
            match count {
                0 => palette.mode.empty().to_owned(),
                1 => "1 result".to_owned(),
                count => format!("{count} results"),
            },
            false,
        ))
        .when(count == 0, |el| {
            el.child(
                div()
                    .id("palette-empty")
                    .debug_selector(|| "palette-empty".into())
                    .px_2()
                    .py_1()
                    .text_color(cx.theme().muted_foreground)
                    .child(palette.mode.empty()),
            )
        })
        .child(
            div()
                .id("palette-results")
                .role(Role::ListBox)
                .aria_label("Results")
                .children(matches.into_iter().zip(names).enumerate().map(
                    |(i, ((_, command), name))| {
                        div()
                            .id(("palette-command", i))
                            .role(Role::ListBoxOption)
                            .aria_label(name.clone())
                            .aria_selected(i == selected)
                            .aria_position_in_set(i + 1)
                            .aria_size_of_set(count)
                            .px_2()
                            .py_1()
                            .when(i == selected, |el| el.bg(cx.theme().accent))
                            .child(name)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.run_palette_command(command, w, cx);
                            }))
                    },
                )),
        )
        .into_any_element()
}
