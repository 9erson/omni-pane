//! Pure copy-path formatting helpers shared by every Copy Path surface.

/// POSIX single-quote a path so it stays strictly literal in sh/zsh/bash.
pub fn posix_quote(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 2);
    out.push('\'');
    for c in path.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Format multiple paths for the clipboard: raw newline-joined for Copy Path.
pub fn format_paths(paths: &[&str]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    Some(paths.join("\n"))
}

/// Format multiple paths POSIX-quoted, space-joined, for Copy POSIX Path.
pub fn format_posix_paths(paths: &[&str]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let quoted: Vec<String> = paths.iter().map(|p| posix_quote(p)).collect();
    Some(quoted.join(" "))
}

/// Toast message: `Path copied` for one path, `N paths copied` for more.
pub fn copy_toast_message(count: usize) -> String {
    match count {
        1 => "Path copied".to_string(),
        n => format!("{n} paths copied"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_quote_wraps_simple_path_in_single_quotes() {
        assert_eq!(posix_quote("/tmp/a.txt"), "'/tmp/a.txt'");
    }

    #[test]
    fn posix_quote_escapes_embedded_single_quotes() {
        assert_eq!(posix_quote("/tmp/it's.txt"), "'/tmp/it'\\''s.txt'");
    }

    #[test]
    fn posix_quote_keeps_metacharacters_literal() {
        assert_eq!(posix_quote("$a `b` \"c\" * \\ x"), "'$a `b` \"c\" * \\ x'");
    }

    #[test]
    fn posix_quote_keeps_newline_and_emoji_literal() {
        assert_eq!(posix_quote("/tmp/naïve 🎉\nnext"), "'/tmp/naïve 🎉\nnext'");
    }

    #[test]
    fn format_paths_returns_none_for_empty_input() {
        assert_eq!(format_paths(&[]), None);
    }

    #[test]
    fn format_paths_newline_joins_raw_paths() {
        assert_eq!(format_paths(&["/a", "/b c"]), Some("/a\n/b c".to_string()));
    }

    #[test]
    fn format_posix_paths_space_joins_quoted_paths() {
        assert_eq!(
            format_posix_paths(&["/a", "/b c", "/it's"]),
            Some("'/a' '/b c' '/it'\\''s'".to_string())
        );
    }

    #[test]
    fn format_posix_paths_returns_none_for_empty_input() {
        assert_eq!(format_posix_paths(&[]), None);
    }

    #[test]
    fn toast_message_says_path_copied_for_one() {
        assert_eq!(copy_toast_message(1), "Path copied");
    }

    #[test]
    fn toast_message_counts_multiple_paths() {
        assert_eq!(copy_toast_message(2), "2 paths copied");
        assert_eq!(copy_toast_message(42), "42 paths copied");
    }
}
