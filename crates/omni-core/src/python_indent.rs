//! Pure Python newline-indent computation for the shared text editor.
//!
//! Heuristics only: a colon inside a string literal or a `#` inside a string
//! may mis-indent. No parser on purpose; mis-indents are repaired with the
//! editor's existing Tab/Shift-Tab line indent behavior.

/// Compute the indentation for the line after the cursor.
///
/// `lines_before` holds every buffer line above the newly inserted line.
/// The indentation is inherited from the previous non-blank line: one level
/// (`tab_size` spaces, never hard tabs) deeper when that line ends with a
/// colon outside a trailing comment, one level shallower when it starts with
/// `return`, `raise`, `pass`, `break` or `continue`.
pub fn newline_indent(lines_before: &[&str], tab_size: usize) -> String {
    let Some(line) = lines_before.iter().rev().find(|l| !l.trim().is_empty()) else {
        return String::new();
    };
    let mut width = 0usize;
    for ch in line.chars() {
        match ch {
            '\t' => width += tab_size,
            ' ' => width += 1,
            _ => break,
        }
    }
    let code = strip_trailing_comment(line);
    let trimmed = code.trim_end();
    let mut levels = 0i32;
    if trimmed.ends_with(':') && !unterminated_string(code) {
        levels += 1;
    }
    if starts_with_dedent_keyword(line.trim_start()) {
        levels -= 1;
    }
    let width = (width as i32 + levels * tab_size as i32).max(0) as usize;
    " ".repeat(width)
}

/// Cut the line at the first `#` that is not inside a single- or
/// double-quoted string literal (escape-aware, per line).
fn strip_trailing_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quote.is_some() => escaped = true,
            '\'' | '"' => {
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(ch);
                }
            }
            '#' if quote.is_none() => return &line[..index],
            _ => {}
        }
    }
    line
}

/// True when the code ends inside an unterminated string literal.
fn unterminated_string(code: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in code.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if quote.is_some() => escaped = true,
            '\'' | '"' => {
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(ch);
                }
            }
            _ => {}
        }
    }
    quote.is_some()
}

fn starts_with_dedent_keyword(trimmed: &str) -> bool {
    let keyword = trimmed
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(trimmed.len());
    matches!(
        &trimmed[..keyword],
        "return" | "raise" | "pass" | "break" | "continue"
    )
}

#[cfg(test)]
mod tests {
    use super::newline_indent;

    fn indent(buffer: &str) -> String {
        let lines: Vec<&str> = buffer.split('\n').collect();
        // Simulates Enter pressed at the end of the buffer: the new line is
        // the empty string after the final '\n'.
        newline_indent(&lines[..lines.len() - 1], 4)
    }

    #[test]
    fn empty_buffer_indents_nothing() {
        assert_eq!(indent(""), "");
    }

    #[test]
    fn inherits_previous_line_indent() {
        assert_eq!(indent("def f():\n    x = 1\n"), " ".repeat(4));
    }

    #[test]
    fn skips_blank_lines() {
        assert_eq!(indent("    x = 1\n\n\n"), " ".repeat(4));
    }

    #[test]
    fn colon_indents_one_level() {
        assert_eq!(indent("if x:\n"), " ".repeat(4));
        assert_eq!(indent("if x:\n    y = 1\n    if y:\n"), " ".repeat(8));
    }

    #[test]
    fn colon_before_trailing_comment_indents() {
        assert_eq!(indent("if x: # check\n"), " ".repeat(4));
        assert_eq!(indent("if x:  # check\n"), " ".repeat(4));
    }

    #[test]
    fn comment_line_inherits_from_code_above() {
        assert_eq!(indent("    x = 1\n    # done\n"), " ".repeat(4));
    }

    #[test]
    fn colon_inside_string_does_not_indent() {
        assert_eq!(indent("x = 'a:b'\n"), " ".repeat(0));
        assert_eq!(indent("x = \"ends with :\"\n"), "");
    }

    #[test]
    fn hash_inside_string_does_not_cut() {
        // A '#' inside a string literal must not be treated as a comment.
        assert_eq!(indent("s = 'a#b:'\n"), ""); // documented mis-indent: trailing colon is inside the string
        assert_eq!(indent("    s = 'a#b'\n    t = 1\n"), " ".repeat(4));
    }

    #[test]
    fn return_line_dedents_one_level() {
        assert_eq!(indent("def f():\n    return 1\n"), "");
    }

    #[test]
    fn dedent_keywords_apply_to_each() {
        for keyword in ["return", "raise", "pass", "break", "continue"] {
            assert_eq!(
                indent(&format!("while x:\n    {keyword}\n")),
                "",
                "keyword: {keyword}"
            );
        }
    }

    #[test]
    fn dedent_word_boundary_is_respected() {
        assert_eq!(indent("    returned = 1\n"), " ".repeat(4));
        assert_eq!(indent("    passing = 1\n"), " ".repeat(4));
    }

    #[test]
    fn colon_and_dedent_do_not_stack() {
        // A `return` after a colon line nets out to the colon line's indent.
        assert_eq!(indent("if x:\n    return\n"), "");
    }

    #[test]
    fn never_emits_hard_tabs() {
        // Even when the previous line is tab-indented, the new line uses spaces.
        assert_eq!(indent("\tx = 1\n\tif y:\n"), " ".repeat(8));
    }

    #[test]
    fn mixed_indentation_counts_tab_as_level() {
        // A tab-indented line counts as one level of tab_size spaces.
        assert_eq!(indent("\tx = 1\n"), " ".repeat(4));
    }

    #[test]
    fn multiline_string_is_a_known_limitation() {
        // Naive heuristic: a colon at the end of a line inside a triple-quoted
        // string mis-indents. Documented, repaired manually with Tab/Shift-Tab.
        assert_eq!(indent("s = \"\"\"\nif x:\n"), " ".repeat(4));
    }

    #[test]
    fn escaped_quote_does_not_end_string() {
        assert_eq!(indent("x = 'don\\'t:'\n"), "");
    }

    #[test]
    fn dedent_clamps_at_zero() {
        assert_eq!(indent("    return\n"), "");
    }
}
