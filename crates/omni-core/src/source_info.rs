//! Bounded Inspector analysis. Never read a path or run a project tool.
use std::collections::BTreeSet;

type Rows = Vec<(String, String)>;
const LIMIT: usize = 64 * 1024;

/// Maximum outline entries returned by bounded analysis (#520, #521).
pub const OUTLINE_CAP: usize = 40;
/// Explicit trailing truncation marker in the house style.
pub const OUTLINE_LIMIT_MARKER: &str = "… (40 item limit)";

/// One navigable outline entry produced by bounded source or heading analysis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineEntry {
    pub label: String,
    /// 1-based line number (for editor tabs) or 0-based entry index (for doc views).
    pub line: usize,
    /// Byte offset in the original UTF-8 text (BOM-adjusted).
    pub byte_offset: usize,
    /// Nesting level (0 for flat symbols, 1..=6 for headings).
    pub level: u8,
}

/// Bounded outline result paired with an explicit truncation flag.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutlineData {
    pub entries: Vec<OutlineEntry>,
    pub truncated: bool,
}

/// #524: Bounded head excerpt of an editor buffer for the Inspector preview
/// card: up to `max_lines` lines and `max_chars` characters, normalizing
/// CRLF/CR line breaks to LF.
pub fn text_excerpt(text: &str, max_lines: usize, max_chars: usize) -> String {
    if text.is_empty() || max_lines == 0 || max_chars == 0 {
        return String::new();
    }
    let sample = &text[..text.floor_char_boundary(text.len().min(max_chars.saturating_mul(4)))];
    let normalized = sample.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    let mut chars_used = 0usize;
    let mut truncated = false;
    for (idx, line) in normalized.split('\n').enumerate() {
        if idx >= max_lines {
            truncated = true;
            break;
        }
        if idx > 0 {
            if chars_used >= max_chars {
                truncated = true;
                break;
            }
            out.push('\n');
            chars_used += 1;
        }
        for ch in line.chars() {
            if chars_used >= max_chars {
                truncated = true;
                break;
            }
            out.push(ch);
            chars_used += 1;
        }
        if truncated {
            break;
        }
    }
    if truncated || sample.len() < text.len() {
        out.push('…');
    }
    out
}

/// Keep only the active sample. Cursor moves and repaints reuse the parse.
#[derive(Default)]
pub struct SourceInfo {
    key: Option<(String, String, bool)>,
    rows: Rows,
    outline: OutlineData,
}

impl SourceInfo {
    fn refresh(&mut self, language: &str, text: &str) -> bool {
        let sample = &text[..text.floor_char_boundary(LIMIT.min(text.len()))];
        let partial = sample.len() != text.len();
        if !self
            .key
            .as_ref()
            .is_some_and(|(lang, old, p)| lang == language && old == sample && *p == partial)
        {
            let (rows, outline) = analyze(language, sample, partial);
            self.rows = rows;
            self.outline = outline;
            self.key = Some((language.into(), sample.into(), partial));
        }
        partial
    }

    pub fn rows(&mut self, language: &str, text: &str) -> Rows {
        let partial = self.refresh(language, text);
        let mut rows = self.rows.clone();
        if partial {
            rows.insert(
                1,
                (
                    "Final newline".into(),
                    if text.ends_with(['\r', '\n']) {
                        "Yes"
                    } else {
                        "No"
                    }
                    .into(),
                ),
            );
        }
        rows
    }

    /// Structured navigable outline for `language` and `text`, reusing the
    /// same bounded 64 KiB sample, 20 ms timeout, and 40-item cap as `rows`.
    pub fn outline(&mut self, language: &str, text: &str) -> OutlineData {
        self.refresh(language, text);
        self.outline.clone()
    }
}

fn analyze(language: &str, sample: &str, partial: bool) -> (Rows, OutlineData) {
    let mut rows = vec![(
        "Encoding".into(),
        if sample.starts_with('\u{feff}') {
            "UTF-8 with BOM"
        } else {
            "UTF-8"
        }
        .into(),
    )];
    let bom_len = if sample.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let text = sample.strip_prefix('\u{feff}').unwrap_or(sample);
    if partial {
        rows.push((
            "Analysis scope".into(),
            format!("First {} bytes only", sample.len()),
        ));
    } else {
        rows.push((
            "Final newline".into(),
            if text.ends_with(['\n', '\r']) {
                "Yes"
            } else {
                "No"
            }
            .into(),
        ));
    }
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    let cr = text.matches('\r').count() - crlf;
    let endings = [(lf, "LF"), (crlf, "CRLF"), (cr, "CR")]
        .into_iter()
        .filter_map(|(n, label)| (n > 0).then_some(label))
        .collect::<Vec<_>>();
    rows.push((
        "Line endings".into(),
        match endings.len() {
            0 => "None".into(),
            1 => endings[0].into(),
            _ => format!("Mixed ({})", endings.join(", ")),
        },
    ));
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut longest = 0;
    let mut paragraphs = 0;
    let mut blank = true;
    let mut spaces = false;
    let mut tabs = false;
    for line in normalized.split('\n') {
        longest = longest.max(line.chars().count());
        let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
        spaces |= indent.contains(' ');
        tabs |= indent.contains('\t');
        let empty = line.trim().is_empty();
        paragraphs += usize::from(blank && !empty);
        blank = empty;
    }
    rows.extend([
        (
            "Indentation".into(),
            match (tabs, spaces) {
                (true, true) => "Mixed",
                (true, false) => "Tabs",
                (false, true) => "Spaces",
                _ => "None",
            }
            .into(),
        ),
        ("Lines".into(), (1 + lf + crlf + cr).to_string()),
        ("Characters".into(), text.chars().count().to_string()),
        ("Longest line".into(), format!("{longest} characters")),
        ("Paragraphs".into(), paragraphs.to_string()),
        (
            "Reading time".into(),
            format!("~{} min", text.split_whitespace().count().div_ceil(200)),
        ),
    ]);
    if (language.eq_ignore_ascii_case("srt") || language.eq_ignore_ascii_case("vtt"))
        && let Ok(subs) = crate::subtitles::parse(&language.to_ascii_lowercase(), text)
    {
        rows.extend(subs.metadata_rows());
    }
    let outline_data =
        if language.eq_ignore_ascii_case("markdown") || language.eq_ignore_ascii_case("html") {
            scan_headings(language, text, bom_len)
        } else {
            outline(language, text, bom_len, &mut rows)
        };
    (rows, outline_data)
}

/// #521: Shared GPUI-free bounded heading scan for Markdown (ATX `#`..`######`)
/// and HTML (`<h1>`..`<h6>`), returning byte offsets in the original text.
pub fn scan_headings(language: &str, text: &str, base_offset: usize) -> OutlineData {
    if language.eq_ignore_ascii_case("markdown") {
        scan_markdown_headings(text, base_offset)
    } else if language.eq_ignore_ascii_case("html") {
        scan_html_headings(text, base_offset)
    } else {
        OutlineData::default()
    }
}

fn scan_markdown_headings(text: &str, base_offset: usize) -> OutlineData {
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut fence: Option<u8> = None;
    let mut offset = 0usize;
    let mut line_no = 0usize;

    for raw_line in text.split_inclusive('\n') {
        line_no += 1;
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start();
        if let Some(ch) = fence {
            if trimmed.bytes().take_while(|&b| b == ch).count() >= 3
                && trimmed.trim_matches(ch as char).trim().is_empty()
            {
                fence = None;
            }
            offset += raw_line.len();
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some(b'`');
            offset += raw_line.len();
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some(b'~');
            offset += raw_line.len();
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) {
            let after = &trimmed[hashes..];
            if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
                let title = after
                    .trim()
                    .trim_end_matches('#')
                    .trim_end()
                    .chars()
                    .take(90)
                    .collect::<String>();
                if !title.is_empty() {
                    if entries.len() == OUTLINE_CAP {
                        truncated = true;
                        break;
                    }
                    entries.push(OutlineEntry {
                        label: title,
                        line: line_no,
                        byte_offset: base_offset + offset,
                        level: hashes as u8,
                    });
                }
            }
        }
        offset += raw_line.len();
    }
    OutlineData { entries, truncated }
}

fn scan_html_headings(text: &str, base_offset: usize) -> OutlineData {
    let mut entries = Vec::new();
    let mut truncated = false;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut line_no = 1usize;

    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line_no += 1;
            i += 1;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip HTML comments.
        if bytes[i..].starts_with(b"<!--") {
            let end = text[i + 4..]
                .find("-->")
                .map(|p| i + 4 + p + 3)
                .unwrap_or(bytes.len());
            line_no += bytes[i..end].iter().filter(|&&b| b == b'\n').count();
            i = end;
            continue;
        }
        // Check for <h1..h6 followed by '>' or whitespace.
        if i + 3 < bytes.len()
            && matches!(bytes[i + 1], b'h' | b'H')
            && (b'1'..=b'6').contains(&bytes[i + 2])
            && matches!(bytes[i + 3], b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
        {
            let level = bytes[i + 2] - b'0';
            let tag_start = i;
            let tag_line = line_no;
            let Some(open_end_rel) = text[i..].find('>') else {
                break;
            };
            let content_start = i + open_end_rel + 1;
            let close_tag = format!("</h{level}>");
            let content_end = find_ascii_case_insensitive(&text[content_start..], &close_tag)
                .map(|p| content_start + p)
                .unwrap_or(bytes.len());
            let label = strip_html_tags(&text[content_start..content_end])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(90)
                .collect::<String>();
            if !label.is_empty() {
                if entries.len() == OUTLINE_CAP {
                    truncated = true;
                    break;
                }
                entries.push(OutlineEntry {
                    label,
                    line: tag_line,
                    byte_offset: base_offset + tag_start,
                    level,
                });
            }
            let next_i = (content_end + close_tag.len()).min(bytes.len());
            line_no += bytes[i..next_i].iter().filter(|&&b| b == b'\n').count();
            i = next_i;
            continue;
        }
        i += 1;
    }
    OutlineData { entries, truncated }
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return None;
    }
    hb.windows(nb.len())
        .position(|w| w.eq_ignore_ascii_case(nb))
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Parse `text`, giving up once `limit` has passed.
fn parse_within(
    grammar: &tree_sitter::Language,
    text: &str,
    limit: std::time::Duration,
) -> Option<tree_sitter::Tree> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(grammar).ok()?;
    let start = std::time::Instant::now();
    let mut stop = |_: &tree_sitter::ParseState| {
        if start.elapsed() > limit {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    };
    let options = tree_sitter::ParseOptions::new().progress_callback(&mut stop);
    parser.parse_with_options(&mut |i, _| &text.as_bytes()[i..], None, Some(options))
}

fn outline(language: &str, text: &str, base_offset: usize, rows: &mut Rows) -> OutlineData {
    let grammar = match language {
        "rust" => tree_sitter_rust::LANGUAGE,
        "python" => tree_sitter_python::LANGUAGE,
        "javascript" => tree_sitter_javascript::LANGUAGE,
        "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        "bash" => tree_sitter_bash::LANGUAGE,
        _ => return OutlineData::default(),
    };
    if language == "bash"
        && let Some(line) = text.lines().next().filter(|s| s.starts_with("#!"))
    {
        rows.push(("Shebang".into(), line.chars().take(160).collect()));
    }
    let limit = std::time::Duration::from_millis(20);
    let Some(tree) = parse_within(&grammar.into(), text, limit) else {
        rows.push(("Outline".into(), "Analysis timed out".into()));
        return OutlineData::default();
    };
    let mut cursor = tree.walk();
    let mut vars = BTreeSet::new();
    let mut overloads = 0usize;
    let mut exported = BTreeSet::new();
    let mut items = Vec::new();
    let mut entries = Vec::new();
    let mut truncated = false;
    // Iterative traversal also handles deeply nested, incomplete drafts.
    'walk: loop {
        let n = cursor.node();
        let field = |key: &str| {
            n.child_by_field_name(key)
                .and_then(|v| text.get(v.byte_range()))
        };
        let label = match n.kind() {
            "impl_item" => field("type").map(|s| format!("impl {s}")),
            "mod_item"
            | "trait_item"
            | "struct_item"
            | "enum_item"
            | "type_item"
            | "function_item"
            | "function_signature_item"
            | "function_definition"
            | "class_definition"
            | "function_declaration"
            | "class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration"
            | "method_definition"
            | "function_signature"
            | "method_signature" => field("name").map(str::to_owned),
            "import_statement" if language != "python" => {
                field("source").map(|s| format!("import {s}"))
            }
            "export_statement" => {
                if let Some(declaration) = n.child_by_field_name("declaration")
                    && let Some(name) = declaration.child_by_field_name("name")
                {
                    exported.insert(&text[name.byte_range()]);
                }
                field("source").map(|s| format!("export from {s}"))
            }
            "export_specifier" => field("alias")
                .or_else(|| field("name"))
                .map(|name| format!("export {name}")),
            "decorator" if language == "python" => {
                if matches!(
                    text[n.byte_range()].trim(),
                    "@overload" | "@typing.overload"
                ) {
                    overloads += 1;
                }
                None
            }
            "variable_declarator"
                if n.parent()
                    .and_then(|p| p.parent())
                    .is_some_and(|p| p.kind() == "export_statement") =>
            {
                field("name").map(|s| format!("export {s}"))
            }
            "variable_declarator"
                if n.child_by_field_name("value").is_some_and(|v| {
                    matches!(v.kind(), "arrow_function" | "function_expression")
                }) =>
            {
                field("name").map(str::to_owned)
            }
            "variable_name" if language == "bash" && vars.len() < 32 => {
                vars.insert(&text[n.byte_range()]);
                None
            }
            _ => None,
        };
        if let Some(label) = label {
            let public = language == "rust"
                && n.child(0)
                    .is_some_and(|c| c.kind() == "visibility_modifier");
            let display_label = format!(
                "{}{}",
                if public { "pub " } else { "" },
                label.chars().take(90).collect::<String>()
            );
            let line = n.start_position().row + 1;
            if entries.len() == OUTLINE_CAP {
                truncated = true;
                items.push(OUTLINE_LIMIT_MARKER.into());
                break;
            }
            items.push(format!("{line}  {display_label}"));
            entries.push(OutlineEntry {
                label: display_label,
                line,
                byte_offset: base_offset + n.start_byte(),
                level: 0,
            });
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    if overloads > 0 {
        rows.push(("Overload decorators".into(), overloads.to_string()));
    }
    if !exported.is_empty() {
        rows.push((
            "Exports".into(),
            exported.into_iter().collect::<Vec<_>>().join(", "),
        ));
    }
    if !vars.is_empty() {
        rows.push((
            "Variables".into(),
            vars.into_iter().collect::<Vec<_>>().join(", "),
        ));
    }
    if !items.is_empty() {
        rows.push(("Outline · line".into(), items.join("\n")));
    }
    OutlineData { entries, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_unicode_and_bounded_samples() {
        let mut info = SourceInfo::default();
        let rows = info.rows("text", "\u{feff}é\r\n\t猫\n a");
        assert!(rows.contains(&("Characters".into(), "8".into())));
        assert!(rows.contains(&("Line endings".into(), "Mixed (LF, CRLF)".into())));
        let rows = info.rows("text", &"猫".repeat(LIMIT));
        assert!(rows.iter().any(|(k, _)| k == "Analysis scope"));
        assert!(rows.contains(&("Final newline".into(), "No".into())));
    }
    #[test]
    fn a_parse_past_its_time_limit_gives_up() {
        let grammar = tree_sitter_rust::LANGUAGE.into();
        let source = "fn f() { let x = 1; }\n".repeat(3_000);
        let parse = |limit| parse_within(&grammar, &source, limit);
        assert!(parse(std::time::Duration::ZERO).is_none());
        assert!(parse(std::time::Duration::from_secs(60)).is_some());
    }
    #[test]
    fn outlines_use_syntax_and_omit_shell_values() {
        for (lang, source) in [
            ("rust", "// fn fake() {}\npub fn real() {}"),
            ("python", "def real(): pass"),
            ("typescript", "interface real {}"),
            ("javascript", "export const real = () => 1"),
            ("bash", "real() { TOKEN=secret; echo $TOKEN; }"),
        ] {
            let rows = SourceInfo::default().rows(lang, source);
            assert!(
                rows.iter()
                    .any(|(k, v)| k.starts_with("Outline") && v.contains("real")),
                "{lang}: {rows:?}"
            );
            assert!(!format!("{rows:?}").contains("fake"));
            assert!(!format!("{rows:?}").contains("secret"));
        }
    }
    #[test]
    fn subtitle_sources_report_cue_metadata() {
        let srt = "1\n00:00:01,000 --> 00:00:04,000\nLine one\n\n2\n00:00:05,000 --> 00:00:09,000\nLine two\n";
        let rows = SourceInfo::default().rows("srt", srt);
        assert!(rows.contains(&("Subtitle format".into(), "SubRip (SRT)".into())));
        assert!(rows.contains(&("Cues".into(), "2".into())));
        assert!(rows.contains(&("Time span".into(), "0:01–0:09".into())));

        let vtt = "WEBVTT\n\n00:02.000 --> 00:06.000\nHello\n";
        let rows = SourceInfo::default().rows("vtt", vtt);
        assert!(rows.contains(&("Subtitle format".into(), "WebVTT".into())));
        assert!(rows.contains(&("Cues".into(), "1".into())));
    }

    #[test]
    fn structured_outline_carries_byte_offsets_and_caps_at_40() {
        let src = "struct Alpha;\npub fn beta() {}\n";
        let mut info = SourceInfo::default();
        let data = info.outline("rust", src);
        assert!(!data.truncated);
        assert_eq!(data.entries.len(), 2);
        assert_eq!(data.entries[0].label, "Alpha");
        assert_eq!(data.entries[0].line, 1);
        assert_eq!(data.entries[0].byte_offset, 0);
        assert_eq!(data.entries[1].label, "pub beta");
        assert_eq!(data.entries[1].line, 2);
        assert_eq!(data.entries[1].byte_offset, src.find("pub fn").unwrap());

        // Plain text produces an empty outline.
        assert!(info.outline("text", "just plain text").entries.is_empty());

        // More than 40 symbols sets truncated = true and stops at 40.
        let many: String = (0..45).map(|i| format!("fn f{i}() {{}}\n")).collect();
        let capped = info.outline("rust", &many);
        assert_eq!(capped.entries.len(), OUTLINE_CAP);
        assert!(capped.truncated);
    }

    #[test]
    fn markdown_and_html_heading_scans_extract_levels_and_byte_offsets() {
        let md = "# Intro\n\n```rust\n# not a heading\n```\n## Details ##\n### Sub\n";
        let mut info = SourceInfo::default();
        let md_out = info.outline("markdown", md);
        assert!(!md_out.truncated);
        assert_eq!(md_out.entries.len(), 3);
        assert_eq!(md_out.entries[0].label, "Intro");
        assert_eq!(md_out.entries[0].level, 1);
        assert_eq!(md_out.entries[0].byte_offset, 0);
        assert_eq!(md_out.entries[1].label, "Details");
        assert_eq!(md_out.entries[1].level, 2);
        assert_eq!(
            md_out.entries[1].byte_offset,
            md.find("## Details").unwrap()
        );
        assert_eq!(md_out.entries[2].label, "Sub");
        assert_eq!(md_out.entries[2].level, 3);

        let html =
            "<!-- <h1>Ignored</h1> --><H1>Main <span>Title</span></H1>\n<h2 id=\"a\">Sec</h2>";
        let html_out = info.outline("html", html);
        assert!(!html_out.truncated);
        assert_eq!(html_out.entries.len(), 2);
        assert_eq!(html_out.entries[0].label, "Main Title");
        assert_eq!(html_out.entries[0].level, 1);
        assert_eq!(html_out.entries[0].byte_offset, html.find("<H1>").unwrap());
        assert_eq!(html_out.entries[1].label, "Sec");
        assert_eq!(html_out.entries[1].level, 2);
        assert_eq!(html_out.entries[1].byte_offset, html.find("<h2").unwrap());
    }

    #[test]
    fn text_excerpt_bounds_lines_chars_and_preserves_utf8() {
        assert_eq!(text_excerpt("", 8, 200), "");
        assert_eq!(text_excerpt("hello\r\nworld", 8, 200), "hello\nworld");
        assert_eq!(text_excerpt("a\nb\nc\nd", 2, 200), "a\nb…");
        assert_eq!(text_excerpt("abcdef", 8, 4), "abcd…");
        assert_eq!(text_excerpt("猫犬鳥魚", 8, 2), "猫犬…");
    }
}
