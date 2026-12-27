use alacritty_terminal::term::TermMode;
use gpui::Keystroke;

pub(super) fn paste(text: &str, mode: TermMode) -> String {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{}\x1b[201~", text.replace(['\x1b', '\x03'], ""))
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r")
    }
}

/// Whether the terminal itself answers `stroke`: with Command on macOS, else
/// with Ctrl+Shift, as Ctrl alone belongs to the shell.
pub(super) fn is_app_chord(stroke: &Keystroke) -> bool {
    let m = stroke.modifiers;
    if cfg!(target_os = "macos") {
        return m.platform;
    }
    m.platform || m.control && m.shift && !m.alt && matches!(stroke.key.as_str(), "a" | "c" | "v")
}

pub(super) fn encode(stroke: &Keystroke, mode: TermMode) -> Option<String> {
    let m = stroke.modifiers;
    if m.platform {
        return None;
    }
    let key = stroke.key.as_str();
    let modifier = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.control as u8;
    let cursor = |suffix| {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{suffix}")
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{suffix}")
        } else {
            format!("\x1b[{suffix}")
        }
    };
    let tilde = |code| {
        if modifier > 1 {
            format!("\x1b[{code};{modifier}~")
        } else {
            format!("\x1b[{code}~")
        }
    };
    Some(match key {
        "enter" => "\r".into(),
        "escape" => "\x1b".into(),
        "backspace" if m.alt => "\x1b\x7f".into(),
        "backspace" => "\x7f".into(),
        "tab" if m.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" | "f2" | "f3" | "f4" => {
            let suffix = (b'P' + key.as_bytes()[1] - b'1') as char;
            if modifier == 1 {
                format!("\x1bO{suffix}")
            } else {
                cursor(suffix)
            }
        }
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        _ if m.control => {
            let code = match key {
                "space" | "@" | "2" => 0,
                "3" => 27,
                "4" => 28,
                "5" => 29,
                "6" => 30,
                "7" | "/" | "-" => 31,
                "8" | "?" => 127,
                _ if key.len() == 1
                    && (b'@'..=b'_').contains(&key.as_bytes()[0].to_ascii_uppercase()) =>
                {
                    key.as_bytes()[0] & 31
                }
                _ => return None,
            };
            char::from(code).to_string()
        }
        _ => stroke.key_char.clone()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_controls_and_mac_shortcuts_are_distinct() {
        let key = |s: &str, mode| encode(&crate::commands::parse_keystroke(s).unwrap(), mode);
        assert_eq!(key("ctrl-c", TermMode::NONE).as_deref(), Some("\x03"));
        assert_eq!(key("ctrl-d", TermMode::NONE).as_deref(), Some("\x04"));
        assert_eq!(key("cmd-k", TermMode::NONE), None);
        assert_eq!(key("up", TermMode::APP_CURSOR).as_deref(), Some("\x1bOA"));
        assert_eq!(
            key("ctrl-left", TermMode::NONE).as_deref(),
            Some("\x1b[1;5D")
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn copy_and_paste_need_shift_so_ctrl_reaches_the_shell() {
        let app = |s: &str| is_app_chord(&crate::commands::parse_keystroke(s).unwrap());
        assert!(app("ctrl-shift-c") && app("ctrl-shift-v") && app("ctrl-shift-a"));
        assert!(!app("ctrl-c") && !app("ctrl-v") && !app("ctrl-shift-left"));
    }

    #[test]
    fn paste_cannot_end_bracket_early() {
        assert_eq!(
            paste("a\x1b[201~\x03b", TermMode::BRACKETED_PASTE),
            "\x1b[200~a[201~b\x1b[201~"
        );
        assert_eq!(paste("a\r\nb\nc", TermMode::NONE), "a\rb\rc");
    }
}
