//! Pure, GPUI-free per-tab footer metrics and summary formatting.
//!
//! Each tab pane renders a subtle single-line footer derived from
//! [`TabFooterInfo`] without adding a global window status bar.

/// Basic counts computed over UTF-8 editor text.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub struct TextMetrics {
    pub lines: usize,
    pub words: usize,
    pub chars: usize,
    pub bytes: usize,
}

impl TextMetrics {
    /// Compute line, word, character, and byte counts for `text`.
    /// Empty text reports 1 line, 0 words, 0 chars, 0 bytes (matching editors).
    pub fn from_text(text: &str) -> Self {
        let bytes = text.len();
        let chars = text.chars().count();
        let words = text.split_whitespace().count();
        let lines = if text.is_empty() {
            1
        } else {
            let mut count = 1usize;
            let raw = text.as_bytes();
            let mut i = 0;
            while i < raw.len() {
                if raw[i] == b'\r' {
                    count += 1;
                    if i + 1 < raw.len() && raw[i + 1] == b'\n' {
                        i += 1;
                    }
                } else if raw[i] == b'\n' {
                    count += 1;
                }
                i += 1;
            }
            count
        };
        Self {
            lines,
            words,
            chars,
            bytes,
        }
    }
}

/// Concise left/right summary strings rendered inside a tab's footer strip.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct TabFooterInfo {
    pub left: String,
    pub right: String,
}

impl TabFooterInfo {
    pub fn new(left: impl Into<String>, right: impl Into<String>) -> Self {
        Self {
            left: left.into(),
            right: right.into(),
        }
    }

    /// Build a footer for a text/code/scratch editor buffer.
    pub fn for_text(language: &str, text: &str) -> Self {
        let m = TextMetrics::from_text(text);
        let lang = if language.trim().is_empty() {
            "Plain Text"
        } else {
            language.trim()
        };
        let line_label = if m.lines == 1 { "line" } else { "lines" };
        let word_label = if m.words == 1 { "word" } else { "words" };
        Self::new(
            format!("{} {line_label} · {} {word_label}", m.lines, m.words),
            format!("{lang} · {}", format_bytes(m.bytes as u64)),
        )
    }

    /// Build a footer from existing viewer metadata key/value rows, picking
    /// the most relevant concise pairs for the tab kind.
    pub fn from_metadata(kind: &str, metadata: &[(String, String)]) -> Self {
        let find = |key: &str| -> Option<&str> {
            metadata
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v.as_str())
                .filter(|v| !v.is_empty())
        };

        let mut left_parts: Vec<String> = Vec::new();
        let mut right_parts: Vec<String> = Vec::new();

        match kind {
            "Image" => {
                if let Some(d) = find("Dimensions") {
                    left_parts.push(d.to_owned());
                }
                if let Some(z) = find("Zoom") {
                    left_parts.push(z.to_owned());
                }
                if let Some(f) = find("Format") {
                    right_parts.push(f.to_owned());
                }
                if let Some(s) = find("Size") {
                    right_parts.push(short_size(s));
                }
            }
            "PDF" => {
                if let Some(p) = find("Page") {
                    left_parts.push(format!("Page {p}"));
                } else if let Some(p) = find("Pages") {
                    left_parts.push(format!("{p} pages"));
                }
                if let Some(z) = find("Zoom") {
                    left_parts.push(z.to_owned());
                }
                right_parts.push("PDF".to_owned());
                if let Some(s) = find("Size") {
                    right_parts.push(short_size(s));
                }
            }
            "Sheet" => {
                if let Some(sh) = find("Sheet") {
                    left_parts.push(sh.to_owned());
                }
                if let Some(r) = find("Rows") {
                    left_parts.push(format!("{r} rows"));
                }
                if let Some(c) = find("Columns") {
                    left_parts.push(format!("{c} cols"));
                }
                if let Some(f) = find("Format") {
                    right_parts.push(f.to_owned());
                }
                if let Some(s) = find("Size") {
                    right_parts.push(short_size(s));
                }
            }
            "Audio" => {
                if let Some(d) = find("Duration") {
                    left_parts.push(d.to_owned());
                }
                if let Some(sp) = find("Speed") {
                    left_parts.push(sp.to_owned());
                }
                if let Some(f) = find("Format") {
                    right_parts.push(f.to_owned());
                }
                if let Some(sr) = find("Sample Rate") {
                    right_parts.push(sr.to_owned());
                }
            }
            "DOCX" | "Markdown" | "JSON Tree" => {
                for key in ["Blocks", "Nodes", "Images", "Words", "Lines"] {
                    if let Some(v) = find(key) {
                        left_parts.push(format!("{v} {}", key.to_ascii_lowercase()));
                    }
                }
                if let Some(t) = find("Truncated") {
                    left_parts.push(t.to_owned());
                }
                right_parts.push(kind.to_owned());
                if let Some(s) = find("Size") {
                    right_parts.push(short_size(s));
                }
            }
            "Directory" => {
                if let Some(p) = find("Path") {
                    left_parts.push(p.to_owned());
                }
                if let Some(i) = find("Items") {
                    right_parts.push(format!("{i} items"));
                }
                right_parts.push("Directory".to_owned());
            }
            "Terminal" => {
                if let Some(d) = find("Directory").or_else(|| find("CWD")) {
                    left_parts.push(d.to_owned());
                }
                right_parts.push("Terminal".to_owned());
            }
            "Browser" => {
                if let Some(u) = find("URL") {
                    left_parts.push(u.to_owned());
                }
                right_parts.push("Browser".to_owned());
            }
            _ => {
                if let Some(s) = find("Size") {
                    left_parts.push(short_size(s));
                }
                if let Some(l) = find("Lines") {
                    left_parts.push(format!("{l} lines"));
                }
                right_parts.push(kind.to_owned());
            }
        }

        if left_parts.is_empty() {
            left_parts.push(kind.to_owned());
        }
        Self::new(left_parts.join(" · "), right_parts.join(" · "))
    }
}

fn short_size(raw: &str) -> String {
    raw.split(" (").next().unwrap_or(raw).to_owned()
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_metrics_handles_empty_unicode_and_crlf() {
        assert_eq!(
            TextMetrics::from_text(""),
            TextMetrics {
                lines: 1,
                words: 0,
                chars: 0,
                bytes: 0,
            }
        );
        assert_eq!(
            TextMetrics::from_text("hello world"),
            TextMetrics {
                lines: 1,
                words: 2,
                chars: 11,
                bytes: 11,
            }
        );
        assert_eq!(
            TextMetrics::from_text("a\r\nb\nc\rd"),
            TextMetrics {
                lines: 4,
                words: 4,
                chars: 8,
                bytes: 8,
            }
        );
        let uni = TextMetrics::from_text("café résumé\n🚀");
        assert_eq!(uni.lines, 2);
        assert_eq!(uni.words, 3);
        assert!(uni.bytes > uni.chars);
    }

    #[test]
    fn footer_for_text_uses_singular_and_plural_labels() {
        let one = TabFooterInfo::for_text("Rust", "hello");
        assert_eq!(one.left, "1 line · 1 word");
        assert_eq!(one.right, "Rust · 5 B");

        let many = TabFooterInfo::for_text("", "one two\nthree");
        assert_eq!(many.left, "2 lines · 3 words");
        assert_eq!(many.right, "Plain Text · 13 B");
    }

    #[test]
    fn footer_from_metadata_covers_supported_kinds() {
        let img = TabFooterInfo::from_metadata(
            "Image",
            &[
                ("Format".into(), "JPEG".into()),
                ("Dimensions".into(), "1920 × 1080 px".into()),
                ("Zoom".into(), "50% (Fit)".into()),
                ("Size".into(), "2.40 MB (2516582 bytes)".into()),
            ],
        );
        assert_eq!(img.left, "1920 × 1080 px · 50% (Fit)");
        assert_eq!(img.right, "JPEG · 2.40 MB");

        let fallback = TabFooterInfo::from_metadata("Custom", &[]);
        assert_eq!(fallback.left, "Custom");
        assert_eq!(fallback.right, "Custom");
    }
}
