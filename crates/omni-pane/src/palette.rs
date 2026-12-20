//! Palette model: query state, mode enum, fuzzy matching and keyboard
//! semantics as GPUI-free logic. Not wired into the app yet — the
//! dispatcher's existing string-prefix implementation keeps running until
//! the migrate slices land; this module is the expand step whose model the
//! dispatcher will adopt. Items are deliberately constructed ahead of
//! wiring, so unused warnings are silenced at the module boundary.

use std::path::PathBuf;

/// The palette's mode. Prefix characters (`@`, `:`, `/`) switch modes at
/// the parse seam; MoveToPane is seeded by the Move Tab command and Files
/// by Find Workspace File.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[allow(dead_code)]
pub enum PaletteMode {
    #[default]
    Commands,
    MoveToPane,
    Tabs,
    Lines,
    Files,
}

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
    /// In MoveToPane: clear the query and return to Commands mode.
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

/// The static palette command table: display name to command.
pub(crate) fn palette_table() -> Vec<(&'static str, crate::commands::Command)> {
    use crate::commands::Command::{self as Command, *};
    use crate::viewer_commands::{
        AudioCommand, ImageViewCommand, PdfCommand, SheetCommand, ViewerCommand,
    };
    let image = |c| Command::Viewer(ViewerCommand::Image(c));
    let pdf = |c| Command::Viewer(ViewerCommand::Pdf(c));
    let sheet = |c| Command::Viewer(ViewerCommand::Sheet(c));
    let audio = |c| Command::Viewer(ViewerCommand::Audio(c));
    vec![
        ("Move Tab to Pane", MoveTab),
        ("New Tab", NewTab),
        ("Next Tab", NextTab),
        ("Previous Tab", PreviousTab),
        ("New Window", NewWindow),
        ("Quit", Quit),
        ("Save As", SaveAs),
        ("New Terminal", Terminal),
        ("New Browser", Browser),
        ("Split Right", SplitRight),
        ("Split Down", SplitDown),
        ("Split Left", SplitLeft),
        ("Split Up", SplitUp),
        ("Focus Pane Left", FocusPaneLeft),
        ("Focus Pane Right", FocusPaneRight),
        ("Focus Pane Up", FocusPaneUp),
        ("Focus Pane Down", FocusPaneDown),
        ("Focus Next Pane", FocusNextPane),
        ("Focus Previous Pane", FocusPreviousPane),
        ("Swap Panes", SwapPanes),
        ("Equalize Splits", EqualizeSplits),
        ("Go to Tab 1", JumpToTab(1)),
        ("Go to Tab 2", JumpToTab(2)),
        ("Go to Tab 3", JumpToTab(3)),
        ("Go to Tab 4", JumpToTab(4)),
        ("Go to Tab 5", JumpToTab(5)),
        ("Go to Tab 6", JumpToTab(6)),
        ("Go to Tab 7", JumpToTab(7)),
        ("Go to Tab 8", JumpToTab(8)),
        ("Go to Last Tab", JumpToLastTab),
        ("Reopen Closed Tab", ReopenClosedTab),
        ("Sort Lines", SortLines),
        ("Deduplicate Lines", DeduplicateLines),
        ("Trim Trailing Whitespace", TrimTrailingWhitespace),
        ("Base64 Encode", Base64Encode),
        ("Base64 Decode", Base64Decode),
        ("URL Encode", UrlEncode),
        ("URL Decode", UrlDecode),
        ("Convert Timestamp", ConvertTimestamp),
        ("Close Tab", Close),
        ("Pin Tab", Pin),
        ("Zen Mode", Zen),
        ("Toggle Explorer", Explorer),
        ("Toggle Inspector", Inspector),
        ("Settings", Settings),
        ("Open File", OpenFile),
        ("Find Workspace File", FindFile),
        ("Find & Replace Across Roots", FindAcrossRoots),
        ("Open Folder", OpenFolder),
        ("Save", Save),
        ("Zoom In", image(ImageViewCommand::ZoomIn)),
        ("Zoom Out", image(ImageViewCommand::ZoomOut)),
        ("Zoom to Fit", image(ImageViewCommand::ZoomFit)),
        ("Actual Size (100%)", image(ImageViewCommand::ZoomActual)),
        ("Pan Image Up", image(ImageViewCommand::PanUp)),
        ("Pan Image Down", image(ImageViewCommand::PanDown)),
        ("Pan Image Left", image(ImageViewCommand::PanLeft)),
        ("Pan Image Right", image(ImageViewCommand::PanRight)),
        ("Next Page", pdf(PdfCommand::NextPage)),
        ("Previous Page", pdf(PdfCommand::PreviousPage)),
        ("Find in PDF", pdf(PdfCommand::OpenFind)),
        ("Find Next Match", pdf(PdfCommand::FindNext)),
        ("Find Previous Match", pdf(PdfCommand::FindPrevious)),
        ("Copy Selection", sheet(SheetCommand::CopySelection)),
        ("Play/Pause Audio", audio(AudioCommand::PlayPause)),
        ("Seek Audio Backward", audio(AudioCommand::SeekBackward)),
        ("Seek Audio Forward", audio(AudioCommand::SeekForward)),
        ("Go to Audio Start", audio(AudioCommand::GoToStart)),
        ("Go to Audio End", audio(AudioCommand::GoToEnd)),
        ("Format JSON", FormatJson),
        ("Minify JSON", MinifyJson),
        ("Validate JSON", ValidateJson),
        ("Show JSON Tree", ShowJsonTree),
        ("Edit Markdown Source", EditMarkdownSource),
        ("Preview Markdown", PreviewMarkdown),
    ]
}

#[allow(dead_code)]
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
    pub fn seed(&mut self, mode: PaletteMode, query: &str) {
        self.mode = mode;
        self.query = query.to_owned();
        self.selected = 0;
    }

    /// Parse one typed character at the seam: a mode prefix switches the
    /// mode and clears the query; anything else (including further prefix
    /// characters mid-query) extends the query text.
    pub fn type_char(&mut self, c: char) {
        if self.query.is_empty()
            && self.mode == PaletteMode::Commands
            && matches!(c, '@' | ':' | '/')
        {
            self.mode = match c {
                '@' => PaletteMode::Tabs,
                ':' => PaletteMode::Lines,
                _ => PaletteMode::Files,
            };
            return;
        }
        self.query.push(c);
    }

    /// Backspace: pop the last query character; popping a mode prefix
    /// returns to Commands mode with an empty query.
    pub fn backspace(&mut self) {
        if let Some(c) = self.query.pop() {
            if self.query.is_empty()
                && matches!(c, '@' | ':' | '/')
                && self.mode != PaletteMode::Commands
            {
                self.mode = PaletteMode::Commands;
            }
        }
        self.selected = 0;
    }

    /// Parse the input value once at the seam: the leading mode prefix (or
    /// the seeded MoveToPane prompt) selects the mode and the remaining
    /// text becomes the match query. Everything downstream matches on the
    /// mode, never on prefix strings.
    pub fn sync_from_input(&mut self, value: &str) {
        const MOVE_PROMPT: &str = "move to pane ";
        if let Some(rest) = value.strip_prefix(MOVE_PROMPT) {
            self.mode = PaletteMode::MoveToPane;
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

    /// The keyboard semantics for one keystroke key name.
    pub fn key(&mut self, key: &str, match_count: usize) -> KeyOutcome {
        match key {
            "escape" => {
                if self.mode == PaletteMode::MoveToPane && !self.query.is_empty() {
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

    /// Current entry count (test and introspection surface).
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The name of a command's palette row, when one exists — the MRU records
/// exactly the commands that are palette rows.
pub fn palette_row_name<T: PartialEq>(
    table: &[(&'static str, T)],
    command: &T,
) -> Option<&'static str> {
    table
        .iter()
        .find(|(_, candidate)| candidate == command)
        .map(|(name, _)| *name)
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
    let query_lower = query.to_lowercase();
    let mut scored: Vec<(u8, Option<usize>, usize, String, T)> = candidates
        .enumerate()
        .map(|(static_index, (name, payload))| (static_index, name.into(), payload))
        .filter(|(_, name, _)| fuzzy_matches(name, query))
        .map(|(static_index, name, payload)| {
            let tier = name_tier(&name, &query_lower);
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
/// recents still lead — the fresh-window dead end is gone.
pub fn files_candidates(recents: &[PathBuf], walked: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(recents.len() + walked.len());
    for path in recents {
        if path.exists() && !out.iter().any(|candidate| candidate == path) {
            out.push(path.clone());
        }
    }
    for path in walked {
        if !out.iter().any(|candidate| candidate == path) {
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
        assert!(mru.is_empty());
        mru.record("Save");
        mru.record("Quit");
        mru.record("Save");
        // "Save" moved to the front; "Quit" stays second, never duplicated.
        assert_eq!(mru.rank("Save"), Some(0));
        assert_eq!(mru.rank("Quit"), Some(1));
        assert_eq!(mru.len(), 2);
        for i in 0..(CommandMru::CAP + 10) {
            mru.record(&format!("command {i}"));
        }
        assert_eq!(mru.len(), CommandMru::CAP);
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
    fn palette_row_name_finds_the_display_name() {
        let table = [("Save", 1), ("Quit", 2)];
        assert_eq!(palette_row_name(&table, &2), Some("Quit"));
        assert_eq!(palette_row_name(&table, &3), None);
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
    fn typing_a_mode_character_switches_modes() {
        let mut p = Palette::open(PaletteMode::Commands);
        p.type_char('@');
        assert_eq!(p.mode, PaletteMode::Tabs);
        assert_eq!(p.query, "");
        p.type_char('a');
        assert_eq!(p.mode, PaletteMode::Tabs);
        assert_eq!(p.query, "a");
        // A prefix character mid-query is an ordinary character.
        p.type_char('@');
        assert_eq!(p.mode, PaletteMode::Tabs);
        assert_eq!(p.query, "a@");
    }

    #[test]
    fn esc_in_move_to_pane_clears_query_and_returns_to_commands() {
        let mut p = Palette::open(PaletteMode::Commands);
        p.seed(PaletteMode::MoveToPane, "move to pane ");
        p.query.push_str("pane 2");
        assert_eq!(
            p.key("escape", 3),
            KeyOutcome::ClearQuery,
            "Esc in MoveToPane clears the query"
        );
        assert_eq!(p.mode, PaletteMode::Commands);
        assert_eq!(p.query, "");
    }

    #[test]
    fn esc_otherwise_closes() {
        let mut p = Palette::open(PaletteMode::Commands);
        p.query.push_str("zoom");
        assert_eq!(p.key("escape", 2), KeyOutcome::Close);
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
        assert_eq!(p.key("up", 3), KeyOutcome::Move(-1));
        assert_eq!(p.selected, 2, "up from 0 wraps to the last row");
        p.selected = 2;
        assert_eq!(p.key("down", 3), KeyOutcome::Move(1));
        assert_eq!(p.selected, 0, "down from the last row wraps to the first");
        // Zero visible matches: no movement.
        assert_eq!(p.key("down", 0), KeyOutcome::None);
    }

    #[test]
    fn enter_executes() {
        let mut p = Palette::open(PaletteMode::Commands);
        assert_eq!(p.key("enter", 5), KeyOutcome::Execute);
    }
}

/// The palette overlay's presentation and input layer, moved from the
/// dispatcher: rendering, keyboard handling (Esc, Up, Down, Enter) and
/// click-to-run end to end, driven by the workspace's matches and
/// listeners. File candidates clear the overlay before running;
/// non-file commands run after clearing; focus returns to the editor
/// after close except after Quit; the Close control dismisses and
/// refocuses.
pub(crate) fn render_overlay_palette(
    this: &crate::Workspace,
    overlay: &crate::commands::Overlay,
    w: &gpui::Window,
    cx: &mut gpui::Context<crate::Workspace>,
) -> gpui::AnyElement {
    use gpui::{KeyDownEvent, div, prelude::*, px};
    use gpui_component::{ActiveTheme, input::Input};
    let crate::commands::Overlay::Palette { input, palette, .. } = overlay else {
        return div().into_any_element();
    };
    let selected = palette.selected;
    let matches = this.palette_matches(&input.read(cx).value().to_string(), cx);
    div()
        .w(px(400.))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
            match event.keystroke.key.as_str() {
                "escape" => {
                    // In MoveToPane, Esc backs out to Commands without
                    // closing; otherwise Esc closes the palette.
                    if let Some(crate::commands::Overlay::Palette { palette, input, .. }) =
                        &this.overlay
                    {
                        if palette.mode == crate::palette::PaletteMode::MoveToPane {
                            input.update(cx, |input, cx| input.set_value("", w, cx));
                            let mut p = palette.clone();
                            p.seed(crate::palette::PaletteMode::Commands, "");
                            if let Some(crate::commands::Overlay::Palette { palette, .. }) =
                                &mut this.overlay
                            {
                                *palette = p;
                            }
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                    }
                    this.overlay = None;
                    this.focus_current(w, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
                "up" | "down" => {
                    let count = if let Some(crate::commands::Overlay::Palette { input, .. }) =
                        &this.overlay
                    {
                        this.palette_matches(&input.read(cx).value().to_string(), cx)
                            .len()
                    } else {
                        0
                    };
                    if let Some(crate::commands::Overlay::Palette { palette, .. }) =
                        &mut this.overlay
                    {
                        if count > 0 {
                            palette.selected = if event.keystroke.key == "up" {
                                (palette.selected + count - 1) % count
                            } else {
                                (palette.selected + 1) % count
                            };
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {}
            }
        }))
        .child(Input::new(input))
        .children(matches.into_iter().enumerate().map(|(i, (name, command))| {
            div()
                .id(("palette-command", i))
                .px_2()
                .py_1()
                .when(i == selected, |el| el.bg(cx.theme().accent))
                .child(crate::commands::shortcut_label(&name, command, w))
                .on_click(cx.listener(move |this, _, w, cx| {
                    if matches!(command, crate::commands::Command::File(_)) {
                        this.run(command, w, cx);
                        this.overlay = None;
                    } else {
                        this.overlay = None;
                        this.run(command, w, cx);
                    }
                    if this.overlay.is_none() && !matches!(command, crate::commands::Command::Quit)
                    {
                        this.focus_current(w, cx);
                    }
                }))
        }))
        .into_any_element()
}
