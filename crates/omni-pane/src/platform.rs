//! What differs between macOS and the other platforms: which commands exist,
//! which keys run them and how keys are written. Everything takes the
//! [`Platform`] as input, so its rules are tested on any host.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use crate::command_registry::{CONTEXT_BINDINGS, EDITOR_SHORTCUTS, GLOBAL_SHORTCUTS};
use crate::commands::Command;
use crate::viewer_commands::{
    DocCommand, EpubCommand, ImageViewCommand, PdfCommand, ScoreCommand, VideoCommand,
    ViewerCommand,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Platform {
    MacOs,
    Linux,
    Windows,
}

pub(crate) const HOST: Platform = if cfg!(target_os = "macos") {
    Platform::MacOs
} else if cfg!(windows) {
    Platform::Windows
} else {
    Platform::Linux
};

/// Whether pages can be shown. The web view needs WebKit's own window on
/// macOS and GTK on Linux, and has not been made to work off macOS.
pub(crate) const WEB_VIEWS: bool = matches!(HOST, Platform::MacOs);

/// Whether deleting can be undone from the system's own trash. The Recycle Bin
/// may erase an item it cannot hold, so Windows does not offer it.
pub(crate) const TRASH: bool = !matches!(HOST, Platform::Windows);

pub(crate) const SHOW_IN_FILE_MANAGER: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else {
    "Show in Folder"
};

/// What the app calls the computer it runs on.
pub(crate) const THIS_COMPUTER: &str = if cfg!(target_os = "macos") {
    "this Mac"
} else {
    "this computer"
};

pub(crate) const REVEAL_IN_FILE_MANAGER: &str = if cfg!(target_os = "macos") {
    "Reveal in Finder"
} else {
    "Reveal in Folder"
};

/// The key context of a terminal tab.
pub(crate) const KEY_CTX_TERMINAL: &str = "Terminal";

/// Whether this build can run `command` at all. What cannot run is offered
/// nowhere: menus, toolbars, the palette, shortcuts and Settings all ask here.
pub(crate) fn offers(command: &Command) -> bool {
    offers_on(HOST, command)
}

pub(crate) fn offers_on(platform: Platform, command: &Command) -> bool {
    if platform == Platform::MacOs {
        return true;
    }
    match command {
        // Pages.
        Command::Browser
        | Command::BrowserNav(_)
        | Command::ExportWebPdf(_)
        | Command::CapturePage
        | Command::CaptureWebsite
        | Command::PreviewHtml
        | Command::EditHtmlSource
        | Command::SplitHtml
        | Command::ToggleHtmlOutline
        // AppKit and Apple's devices.
        | Command::Print
        | Command::Share
        | Command::Speak
        | Command::StopSpeaking
        | Command::SpeakFaster
        | Command::SpeakSlower
        | Command::NewFromClipboard
        | Command::TakeScreenshot(_)
        | Command::ImportFromScanner
        | Command::ImportFromDevice
        | Command::ImportFromCamera
        | Command::HideApp
        | Command::HideOthers
        | Command::ShowAllApps
        | Command::About
        | Command::QuickLook
        // Application discovery.
        | Command::OpenWith
        | Command::OpenWithApp(_)
        // The engraving library is not bundled.
        | Command::ExportScorePdf
        // Only the macOS build is published.
        | Command::CheckForUpdates => false,
        Command::DeleteFile => platform != Platform::Windows,
        // The command line it types is a Unix shell's.
        Command::RunPythonScript => platform != Platform::Windows,
        Command::Viewer(viewer) => viewer_offers(viewer),
        _ => true,
    }
}

/// The same for a viewer's own verbs, all of them alike off macOS.
fn viewer_offers(command: &ViewerCommand) -> bool {
    match command {
        ViewerCommand::Image(verb) => !matches!(
            verb,
            // Vision.
            ImageViewCommand::SelectSmartLasso
                | ImageViewCommand::RemoveBackground
                | ImageViewCommand::ToggleLiveText
                | ImageViewCommand::SelectAllText
                | ImageViewCommand::CopyText
                // ColorSync.
                | ImageViewCommand::AssignProfile
                | ImageViewCommand::ConvertProfile
                | ImageViewCommand::SoftProofProfile
                | ImageViewCommand::ToggleSoftProof
                // Signatures are sealed with a Keychain key.
                | ImageViewCommand::AddSignature
                | ImageViewCommand::PlaceSignature(_)
                // ImageIO writes these.
                | ImageViewCommand::Export
                | ImageViewCommand::ExportWith(_)
                | ImageViewCommand::ShowLocationInMaps
        ),
        ViewerCommand::Pdf(verb) => !matches!(
            verb,
            PdfCommand::RecognizeText
                | PdfCommand::InsertPagesFromScanner
                | PdfCommand::CaptureSignature
                | PdfCommand::CaptureSignatureFromDevice
                | PdfCommand::CaptureSignatureFromCamera
                | PdfCommand::PlaceSavedSignature(_)
                | PdfCommand::DeleteSavedSignature(_)
                | PdfCommand::OpenInPreview
        ),
        // Playback, markers and frames are AVFoundation; FFmpeg does the rest.
        ViewerCommand::Video(verb) => {
            !verb.needs_native()
                && !matches!(
                    verb,
                    VideoCommand::PlayPause
                        | VideoCommand::SeekBackward
                        | VideoCommand::SeekForward
                        | VideoCommand::SeekTo(_)
                )
        }
        ViewerCommand::Epub(verb) => !matches!(verb, EpubCommand::ExportRichPdf),
        ViewerCommand::Doc(verb) => {
            !matches!(verb, DocCommand::Export(export) if *export == crate::docx::DocExport::Pdf)
        }
        ViewerCommand::Score(verb) => matches!(
            verb,
            ScoreCommand::ToggleProblems | ScoreCommand::ShowMeasure(_) | ScoreCommand::Dismiss
        ),
        _ => true,
    }
}

/// The key a default runs on: the tables are written for macOS, and this is
/// the one place that turns their Command key into Ctrl.
///
/// Defaults that already use Ctrl would then share a key with one that used
/// Command, so they move: tabs by number to Alt, as browsers do, and the next
/// and previous pane to Page Down and Page Up.
fn default_key(platform: Platform, key: &str) -> Cow<'_, str> {
    if platform == Platform::MacOs {
        return key.into();
    }
    match key {
        "ctrl-alt-right" => return "ctrl-alt-pagedown".into(),
        "ctrl-alt-left" => return "ctrl-alt-pageup".into(),
        _ => {}
    }
    if let Some(digit) = key.strip_prefix("ctrl-")
        && digit.len() == 1
        && digit.bytes().all(|b| b.is_ascii_digit())
    {
        return format!("alt-{digit}").into();
    }
    key.replace("cmd", "ctrl").into()
}

/// [`default_key`] on this platform, for a key outside the tables.
pub(crate) fn key(key: &'static str) -> &'static str {
    static KEPT: Mutex<BTreeMap<&str, &str>> = Mutex::new(BTreeMap::new());
    KEPT.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_insert_with(|| kept(HOST, key))
}

/// Lives as long as the literal it replaces; call it once per key.
fn kept(platform: Platform, key: &'static str) -> &'static str {
    match default_key(platform, key) {
        Cow::Borrowed(key) => key,
        Cow::Owned(key) => key.leak(),
    }
}

type Global = (&'static str, Command, bool);
type Editor = (&'static str, Command);
type Context = (&'static str, Command, &'static str);

/// The default shortcuts of one platform.
struct Defaults {
    global: Vec<Global>,
    editor: Vec<Editor>,
    context: Vec<Context>,
}

impl Defaults {
    fn new(platform: Platform) -> Self {
        let key = |key| kept(platform, key);
        let mut context: Vec<Context> = CONTEXT_BINDINGS
            .iter()
            .filter(|(_, command, _)| offers_on(platform, command))
            .map(|&(k, command, ctx)| (key(k), command, ctx))
            .collect();
        if platform != Platform::MacOs {
            // A terminal keeps Ctrl+K for the shell, which no shell tells
            // apart from Ctrl+Shift+K.
            context.push(("ctrl-shift-k", Command::Palette, KEY_CTX_TERMINAL));
        }
        Self {
            global: GLOBAL_SHORTCUTS
                .iter()
                .filter(|(_, command, _)| offers_on(platform, command))
                .map(|&(k, command, low)| (key(k), command, low))
                .collect(),
            editor: EDITOR_SHORTCUTS
                .iter()
                .map(|&(k, command)| (key(k), command))
                .collect(),
            context,
        }
    }
}

static DEFAULTS: LazyLock<Defaults> = LazyLock::new(|| Defaults::new(HOST));

/// [`GLOBAL_SHORTCUTS`] as this platform has them.
pub(crate) fn global_shortcuts() -> &'static [Global] {
    &DEFAULTS.global
}

/// [`EDITOR_SHORTCUTS`] as this platform has them.
pub(crate) fn editor_shortcuts() -> &'static [Editor] {
    &DEFAULTS.editor
}

/// [`CONTEXT_BINDINGS`] as this platform has them.
pub(crate) fn context_bindings() -> &'static [Context] {
    &DEFAULTS.context
}

/// Whether a focused terminal passes `key` on to its shell, although it is an
/// app shortcut elsewhere. Ctrl+Tab and Ctrl+Alt with an arrow or a page key
/// stay with the app: they mean nothing to a shell.
fn belongs_to_shell(platform: Platform, key: &str) -> bool {
    if platform == Platform::MacOs {
        return false;
    }
    let Ok(stroke) = crate::commands::parse_keystroke(key) else {
        return false;
    };
    let m = stroke.modifiers;
    m.control
        && !m.shift
        && !m.platform
        && stroke.key != "tab"
        && !(m.alt && stroke.key.chars().count() > 1)
}

/// The default shortcuts a focused terminal must not see as shortcuts.
pub(crate) fn shell_keys() -> impl Iterator<Item = &'static str> {
    global_shortcuts()
        .iter()
        .map(|(key, _, _)| *key)
        .filter(|key| belongs_to_shell(HOST, key))
}

/// Whether the key that shortcuts and additive clicks use is held: Command on
/// macOS, else Ctrl.
pub(crate) fn secondary(modifiers: &gpui::Modifiers) -> bool {
    if HOST == Platform::MacOs {
        modifiers.platform
    } else {
        modifiers.control
    }
}

/// Whether macOS's Control key is held, which there differs from the one for
/// shortcuts: with it, a click opens the context menu.
pub(crate) fn mac_control(modifiers: &gpui::Modifiers) -> bool {
    HOST == Platform::MacOs && modifiers.control
}

/// Shortcut text written with macOS symbols, as this platform writes keys.
pub(crate) fn glyphs(text: &str) -> String {
    glyphs_on(HOST, text)
}

fn glyphs_on(platform: Platform, text: &str) -> String {
    if platform == Platform::MacOs {
        return text.to_owned();
    }
    let modifiers = [
        ("Ctrl", &['⌘', '⌃'][..]),
        ("Alt", &['⌥']),
        ("Shift", &['⇧']),
    ];
    let mut parts: Vec<&str> = modifiers
        .iter()
        .filter(|(_, symbols)| text.contains(*symbols))
        .map(|(name, _)| *name)
        .collect();
    let key = text.trim_start_matches(['⌘', '⌃', '⌥', '⇧']);
    parts.push(match key {
        "↩" | "⏎" => "Enter",
        "⌫" => "Backspace",
        "⌦" => "Delete",
        "↑" => "Up",
        "↓" => "Down",
        "←" => "Left",
        "→" => "Right",
        key => key,
    });
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const PORTED: [Platform; 2] = [Platform::Linux, Platform::Windows];

    fn stroke(key: &str) -> (gpui::Modifiers, String) {
        let stroke = crate::commands::parse_keystroke(key).unwrap();
        (stroke.modifiers, stroke.key)
    }

    #[test]
    fn command_becomes_ctrl_and_what_it_displaces_moves() {
        for (mac, other) in [
            ("cmd-k", "ctrl-k"),
            ("cmd-alt-shift-left", "ctrl-alt-shift-left"),
            ("cmd--", "ctrl--"),
            ("ctrl-tab", "ctrl-tab"),
            ("ctrl-1", "alt-1"),
            ("ctrl-alt-right", "ctrl-alt-pagedown"),
            ("shift-enter", "shift-enter"),
        ] {
            assert_eq!(default_key(Platform::MacOs, mac), mac);
            for platform in PORTED {
                assert_eq!(default_key(platform, mac), other);
            }
        }
    }

    /// Two different macOS keys never become one, so no context can gain a
    /// conflict it does not have on macOS.
    #[test]
    fn no_two_defaults_land_on_one_key() {
        let raw = GLOBAL_SHORTCUTS
            .iter()
            .map(|(key, _, _)| *key)
            .chain(EDITOR_SHORTCUTS.iter().map(|(key, _)| *key))
            .chain(CONTEXT_BINDINGS.iter().map(|(key, _, _)| *key))
            .filter(|key| !key.is_empty());
        let mut from = HashMap::new();
        for mac in raw {
            let mapped = stroke(&default_key(Platform::Linux, mac));
            let first = from.entry(mapped).or_insert_with(|| stroke(mac));
            assert_eq!(*first, stroke(mac), "{mac} shares its key off macOS");
        }
    }

    #[test]
    fn no_context_runs_two_commands_from_one_key() {
        for platform in [Platform::MacOs, Platform::Linux, Platform::Windows] {
            let defaults = Defaults::new(platform);
            let global = defaults.global.iter().map(|&(k, c, _)| (k, c, "global"));
            let editor = defaults.editor.iter().map(|&(k, c)| (k, c, "editor"));
            let mut seen = HashMap::new();
            for (key, command, ctx) in global.chain(editor).chain(defaults.context) {
                if key.is_empty() {
                    continue;
                }
                let first = *seen.entry((ctx, stroke(key))).or_insert(command);
                assert_eq!(first, command, "{platform:?}: {key} in {ctx}");
            }
        }
    }

    #[test]
    fn defaults_use_no_command_key_off_macos() {
        for platform in PORTED {
            let defaults = Defaults::new(platform);
            for key in defaults
                .global
                .iter()
                .map(|row| row.0)
                .chain(defaults.editor.iter().map(|row| row.0))
                .chain(defaults.context.iter().map(|row| row.0))
                .filter(|key| !key.is_empty())
            {
                assert!(!stroke(key).0.platform, "{platform:?}: {key}");
            }
        }
    }

    #[test]
    fn a_shell_gets_its_ctrl_chords_and_the_palette_stays_reachable() {
        let linux = Platform::Linux;
        for key in [
            "ctrl-c",
            "ctrl-w",
            "ctrl-k",
            "ctrl-z",
            "ctrl-/",
            "ctrl-alt-b",
        ] {
            assert!(belongs_to_shell(linux, key), "{key}");
            assert!(!belongs_to_shell(Platform::MacOs, key), "{key}");
        }
        for key in ["ctrl-shift-k", "ctrl-tab", "alt-1", "ctrl-alt-left"] {
            assert!(!belongs_to_shell(linux, key), "{key}");
        }
        let palette = Defaults::new(linux)
            .context
            .into_iter()
            .find(|row| row.2 == KEY_CTX_TERMINAL)
            .unwrap();
        assert_eq!(palette.1, Command::Palette);
        assert!(!belongs_to_shell(linux, palette.0));
    }

    #[test]
    fn quit_is_reachable_without_a_menu_bar() {
        for platform in PORTED {
            assert!(
                Defaults::new(platform)
                    .global
                    .iter()
                    .any(|row| row.1 == Command::Quit)
            );
        }
        assert!(crate::command_registry::palette_label(&Command::Quit).is_some());
    }

    #[test]
    fn symbols_are_spelled_out_off_macos() {
        for (mac, other) in [
            ("⌘↓", "Ctrl+Down"),
            ("⌥⌘⇧C", "Ctrl+Alt+Shift+C"),
            ("⌫", "Backspace"),
            ("Space", "Space"),
        ] {
            assert_eq!(glyphs_on(Platform::MacOs, mac), mac);
            assert_eq!(glyphs_on(Platform::Linux, mac), other);
        }
    }
}
