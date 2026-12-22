//! Bounded Inspector analysis. Never read a path or run a project tool.
use std::collections::BTreeSet;

type Rows = Vec<(String, String)>;
const LIMIT: usize = 64 * 1024;

/// Keep only the active sample. Cursor moves and repaints reuse the parse.
#[derive(Default)]
pub struct SourceInfo {
    key: Option<(String, String, bool)>,
    rows: Rows,
}

impl SourceInfo {
    pub fn rows(&mut self, language: &str, text: &str) -> Rows {
        let sample = &text[..text.floor_char_boundary(LIMIT.min(text.len()))];
        let partial = sample.len() != text.len();
        if !self
            .key
            .as_ref()
            .is_some_and(|(lang, old, p)| lang == language && old == sample && *p == partial)
        {
            self.rows = analyze(language, sample, partial);
            self.key = Some((language.into(), sample.into(), partial));
        }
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
}

fn analyze(language: &str, sample: &str, partial: bool) -> Rows {
    let mut rows = vec![(
        "Encoding".into(),
        if sample.starts_with('\u{feff}') {
            "UTF-8 with BOM"
        } else {
            "UTF-8"
        }
        .into(),
    )];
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
    outline(language, text, &mut rows);
    rows
}

fn outline(language: &str, text: &str, rows: &mut Rows) {
    let grammar = match language {
        "rust" => tree_sitter_rust::LANGUAGE,
        "python" => tree_sitter_python::LANGUAGE,
        "javascript" => tree_sitter_javascript::LANGUAGE,
        "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        "bash" => tree_sitter_bash::LANGUAGE,
        _ => return,
    };
    if language == "bash"
        && let Some(line) = text.lines().next().filter(|s| s.starts_with("#!"))
    {
        rows.push(("Shebang".into(), line.chars().take(160).collect()));
    }
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&grammar.into()).is_err() {
        return;
    }
    let start = std::time::Instant::now();
    let mut stop = |_: &tree_sitter::ParseState| start.elapsed().as_millis() > 20;
    let options = tree_sitter::ParseOptions::new().progress_callback(&mut stop);
    let Some(tree) =
        parser.parse_with_options(&mut |i, _| &text.as_bytes()[i..], None, Some(options))
    else {
        rows.push(("Outline".into(), "Analysis timed out".into()));
        return;
    };
    let mut cursor = tree.walk();
    let mut vars = BTreeSet::new();
    let mut overloads = 0usize;
    let mut exported = BTreeSet::new();
    let mut items = Vec::new();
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
            items.push(format!(
                "{}  {}{}",
                n.start_position().row + 1,
                if public { "pub " } else { "" },
                label.chars().take(90).collect::<String>()
            ));
            if items.len() == 40 {
                items.push("… (40 item limit)".into());
                break;
            }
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
}
