//! Palette model: query state, mode enum, fuzzy matching and keyboard
//! semantics as GPUI-free logic. Not wired into the app yet — the
//! dispatcher's existing string-prefix implementation keeps running until
//! the migrate slices land; this module is the expand step whose model the
//! dispatcher will adopt. Items are deliberately constructed ahead of
//! wiring, so unused warnings are silenced at the module boundary.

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
        ("Close Tab", Close),
        ("Pin Tab", Pin),
        ("Maximize Pane", Maximize),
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

#[cfg(test)]
mod tests {
    use super::*;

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
