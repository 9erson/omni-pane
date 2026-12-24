//! File conversions use immutable snapshots and never replace an existing file.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub enum Export {
    Html,
    Plain,
    HtmlPlain,
    HtmlMarkdown,
    Markdown,
    Notebook,
    JsonLines,
    Json,
    Csv,
    Tsv,
    Yaml,
    Toml,
    Lf,
    Crlf,
    Utf16,
    BinaryPlist,
}

impl Export {
    pub fn extension(self, ext: &str) -> &str {
        match self {
            Self::BinaryPlist => "plist",
            Self::Html => "html",
            Self::Plain | Self::HtmlPlain => "txt",
            Self::Markdown | Self::HtmlMarkdown => "md",
            Self::Notebook => "ipynb",
            Self::JsonLines => "jsonl",
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Yaml => "yaml",
            Self::Toml => "toml",
            _ if ext.is_empty() => "txt",
            _ => ext,
        }
    }

    pub fn applies(self, ext: &str, json: bool) -> bool {
        match self {
            Self::Html => matches!(ext, "md" | "markdown"),
            Self::HtmlPlain | Self::HtmlMarkdown => {
                crate::languages::extension_language(ext) == "html"
            }
            Self::Plain => matches!(ext, "md" | "markdown" | "srt" | "vtt"),
            Self::Markdown => !matches!(ext, "md" | "markdown"),
            Self::BinaryPlist => ext == "plist",
            Self::Notebook => ext == "py",
            Self::JsonLines | Self::Yaml | Self::Toml => json,
            Self::Json => matches!(ext, "yaml" | "yml" | "toml" | "jsonl" | "ndjson"),
            Self::Csv | Self::Tsv => json || matches!(ext, "jsonl" | "ndjson"),
            _ => true,
        }
    }

    pub fn convert(self, ext: &str, text: &str) -> Result<Vec<u8>> {
        let result = match self {
            Self::Lf | Self::Crlf => {
                let lf = text.replace("\r\n", "\n").replace('\r', "\n");
                if self == Self::Crlf {
                    lf.replace('\n', "\r\n")
                } else {
                    lf
                }
            }
            Self::BinaryPlist => {
                let value = plist::Value::from_reader_xml(text.as_bytes())?;
                let mut bytes = Vec::new();
                value.to_writer_binary(&mut bytes)?;
                return Ok(bytes);
            }
            Self::Utf16 => {
                return Ok(std::iter::once(0xfeffu16)
                    .chain(text.strip_prefix('\u{feff}').unwrap_or(text).encode_utf16())
                    .flat_map(u16::to_le_bytes)
                    .collect());
            }
            Self::Markdown => {
                let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
                ensure!(longest < 4096, "Cannot safely fence this source");
                let fence = "`".repeat(3.max(longest + 1));
                let lang = crate::languages::extension_language(ext);
                let lang = if lang.chars().all(|c| c.is_ascii_alphanumeric()) {
                    lang
                } else {
                    ""
                };
                format!("{fence}{lang}\n{text}\n{fence}\n")
            }
            Self::Notebook => serde_json::to_string_pretty(&serde_json::json!({
                "nbformat":4,"nbformat_minor":4,"metadata":{},
                "cells":[{"cell_type":"code","metadata":{},"source":text,"execution_count":null,"outputs":[]}]
            }))?,
            Self::Plain if matches!(ext, "srt" | "vtt") => {
                crate::subtitles::parse(ext, text)?.plain_transcript()
            }
            Self::Html | Self::Plain => markdown(text, self == Self::Html),
            Self::HtmlPlain => crate::html::to_plain_text(text),
            Self::HtmlMarkdown => crate::html::to_markdown(text),
            target => {
                let value = match ext {
                    "yaml" | "yml" => serde_yaml::from_str::<Value>(text)?,
                    "toml" => serde_json::to_value(toml::from_str::<toml::Value>(text)?)?,
                    "jsonl" | "ndjson" => Value::Array(
                        text.lines()
                            .enumerate()
                            .filter(|(_, l)| !l.trim().is_empty())
                            .map(|(i, l)| {
                                parse_json(l)
                                    .with_context(|| format!("Invalid record on line {}", i + 1))
                            })
                            .collect::<Result<_>>()?,
                    ),
                    _ => parse_json(text)?,
                };
                match target {
                    Self::Json => serde_json::to_string_pretty(&value)?,
                    Self::JsonLines => {
                        let mut out = String::new();
                        for row in value.as_array().context("Expected an array of records")? {
                            out.push_str(&serde_json::to_string(row)?);
                            out.push('\n');
                        }
                        out
                    }
                    Self::Yaml => serde_yaml::to_string(&value)?,
                    Self::Toml => toml::to_string_pretty(&value)?,
                    Self::Csv | Self::Tsv => {
                        table(&value, if target == Self::Csv { ',' } else { '\t' })?
                    }
                    _ => unreachable!(),
                }
            }
        };
        Ok(result.into_bytes())
    }
}

fn parse_json(text: &str) -> Result<Value> {
    let value: Value = serde_json::from_str(text)?;
    ensure!(
        same_tokens(text, &serde_json::to_string(&value)?),
        "JSON contains duplicate keys or normalized numbers or escapes. Export cancelled to preserve original tokens"
    );
    Ok(value)
}

// Compare outside-string whitespace only. Significant spaces and escaped quotes stay intact.
pub fn same_tokens(before: &str, after: &str) -> bool {
    fn tokens(s: &str) -> impl Iterator<Item = u8> + '_ {
        let (mut quoted, mut escaped) = (false, false);
        s.bytes().filter(move |&b| {
            if escaped {
                escaped = false;
            } else if quoted && b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = !quoted;
            }
            quoted || !b.is_ascii_whitespace()
        })
    }
    tokens(before).eq(tokens(after))
}

fn table(value: &Value, delimiter: char) -> Result<String> {
    let records = value.as_array().context("Expected an array of records")?;
    let first = records
        .first()
        .and_then(Value::as_object)
        .context("Expected a non-empty array of objects")?;
    ensure!(
        !first.is_empty() && first.len().saturating_mul(records.len()) <= 2_000_000,
        "Empty or oversized table"
    );
    let mut rows = vec![first.keys().cloned().collect::<Vec<_>>()];
    for record in records {
        let obj = record
            .as_object()
            .context("Expected an object in every row")?;
        ensure!(obj.len() == first.len(), "Inconsistent columns");
        let mut row = Vec::new();
        for key in first.keys() {
            row.push(match obj.get(key).context("Inconsistent columns")? {
                Value::String(s) => s.clone(),
                v @ (Value::Number(_) | Value::Bool(_)) => v.to_string(),
                _ => bail!("Column {key} contains null or nested data. Use JSON Lines instead"),
            });
        }
        rows.push(row);
    }
    Ok(crate::csv::serialize_delimited(&rows, delimiter))
}

/// The HTML body Markdown renders to, raw HTML in the source kept as text.
pub(crate) fn markdown_body(text: &str) -> String {
    let document = markdown(text, true);
    match document.split_once("<title>Markdown</title>\n") {
        Some((_, body)) => body.to_owned(),
        None => document,
    }
}

fn markdown(text: &str, html: bool) -> String {
    use pulldown_cmark::{Event, Options, Parser, TagEnd};
    let events = Parser::new_ext(
        text,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    );
    let mut out = String::new();
    if html {
        out.push_str("<!doctype html><meta charset=utf-8><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><title>Markdown</title>\n");
        pulldown_cmark::html::push_html(
            &mut out,
            events.map(|e| match e {
                Event::Html(t) | Event::InlineHtml(t) => Event::Text(t),
                other => other,
            }),
        );
    } else {
        for e in events {
            match e {
                Event::Text(t) | Event::Code(t) => out.push_str(&t),
                Event::SoftBreak
                | Event::HardBreak
                | Event::End(
                    TagEnd::Paragraph
                    | TagEnd::Heading(_)
                    | TagEnd::Item
                    | TagEnd::TableRow
                    | TagEnd::CodeBlock,
                ) => out.push('\n'),
                Event::End(TagEnd::TableCell) => out.push('\t'),
                Event::TaskListMarker(done) => out.push_str(if done { "[x] " } else { "[ ] " }),
                _ => {}
            }
        }
    }
    out
}

pub fn write_copy(path: &Path, bytes: &[u8]) -> Result<()> {
    let stage = crate::jobs::JobStage::beside(path)?;
    let staged = stage.file("export");
    std::fs::write(&staged, bytes)?;
    crate::jobs::publish_no_clobber(&staged, path, crate::jobs::Collision::Refuse)
        .context("Choose a new file name. Existing files are protected")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_preservation() {
        assert!(same_tokens(r#"{"a b": "x\" y"}"#, r#"{ "a b":"x\" y" }"#));
        assert!(!same_tokens(r#"{"a":1,"a":2}"#, r#"{"a":2}"#));
        assert!(!same_tokens("1e2", "100.0"));
        assert!(!same_tokens(r#""a b""#, r#""ab""#));
    }
    #[test]
    fn records() {
        let data = "[{\"a\":\"a,b\",\"b\":2},{\"b\":3,\"a\":\"001\"}]";
        let lines = Export::JsonLines.convert("json", data).unwrap();
        assert_eq!(
            Export::Csv.convert("json", data).unwrap(),
            Export::Csv
                .convert("jsonl", std::str::from_utf8(&lines).unwrap())
                .unwrap()
        );
        assert!(Export::Csv.convert("json", r#"[{"a":null}]"#).is_err());
        assert!(
            Export::Json
                .convert("jsonl", "{}\nbad")
                .unwrap_err()
                .to_string()
                .contains("line 2")
        );
    }
    #[test]
    fn copies() {
        assert_eq!(
            Export::Utf16.convert("txt", "A").unwrap(),
            [255, 254, 65, 0]
        );
        assert_eq!(
            Export::Crlf.convert("txt", "a\rb\r\nc").unwrap(),
            b"a\r\nb\r\nc"
        );
        let html = String::from_utf8(
            Export::Html
                .convert("md", "# Heading\n\n<script>bad()</script>")
                .unwrap(),
        )
        .unwrap();
        assert!(html.contains("<h1>Heading</h1>") && !html.contains("<script>"));
        for ext in ["html", "htm", "xhtml"] {
            assert!(Export::HtmlPlain.applies(ext, false));
            assert!(Export::HtmlMarkdown.applies(ext, false));
        }
        assert!(!Export::HtmlMarkdown.applies("md", false));
        assert_eq!(Export::HtmlPlain.extension("html"), "txt");
        assert_eq!(Export::HtmlMarkdown.extension("html"), "md");
        assert_eq!(
            Export::HtmlMarkdown
                .convert("html", "<h1>T</h1><script>x</script>")
                .unwrap(),
            b"# T\n"
        );
        assert!(Export::Plain.applies("srt", false));
        assert!(Export::Plain.applies("vtt", false));
        assert!(!Export::Plain.applies("txt", false));
        assert_eq!(
            String::from_utf8(
                Export::Plain
                    .convert("srt", "1\n00:00:01,000 --> 00:00:02,000\n<i>Hi</i>\n")
                    .unwrap()
            )
            .unwrap(),
            "Hi\n"
        );
        let path = std::env::temp_dir().join(format!("omni-export-{}", std::process::id()));
        write_copy(&path, b"source").unwrap();
        assert!(write_copy(&path, b"copy").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"source");
        std::fs::remove_file(path).unwrap();
    }
}

/// Export exactly the displayed entries. Avoid following links or persisting absolute paths.
pub fn manifest(paths: &[std::path::PathBuf], json: bool) -> Result<Vec<u8>> {
    let mut entries = Vec::new();
    let mut rows = vec![vec![
        "Name".to_string(),
        "Kind".to_string(),
        "Bytes".to_string(),
    ]];
    for path in paths {
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .context("A filename cannot be represented as UTF-8")?;
        let meta = path.symlink_metadata()?;
        let kind = if meta.is_symlink() {
            "Link"
        } else if meta.is_dir() {
            "Folder"
        } else {
            "File"
        };
        let bytes = meta.is_file().then_some(meta.len());
        if json {
            entries.push(serde_json::json!({"name":name,"kind":kind,"bytes":bytes}));
        } else {
            let name = if name.starts_with(['=', '+', '-', '@', '\t', '\r']) {
                format!("'{name}")
            } else {
                name.to_owned()
            };
            rows.push(vec![
                name,
                kind.to_owned(),
                bytes.map(|b| b.to_string()).unwrap_or_default(),
            ]);
        }
    }
    if json {
        Ok(serde_json::to_vec_pretty(&entries)?)
    } else {
        Ok(crate::csv::serialize_delimited(&rows, ',').into_bytes())
    }
}
