//! Read-only projections of an editor snapshot. No scripts or external resources.
use anyhow::{Result, ensure};
use serde_json::Value;
use std::fmt::Write;

pub fn compare(saved: &str, draft: &str) -> String {
    if saved == draft {
        return "No changes since the last save.".into();
    }
    similar::TextDiff::configure()
        .timeout(std::time::Duration::from_millis(400))
        .diff_lines(saved, draft)
        .unified_diff()
        .header("Saved", "Draft")
        .to_string()
}

pub fn read(ext: &str, text: &str) -> Result<String> {
    ensure!(
        text.len() <= crate::buffers::MAX_EDITABLE_BYTES,
        "Input exceeds the reading limit"
    );
    let mut out = String::new();
    match ext {
        "yaml" | "yml" | "toml" | "json" | "ipynb" | "geojson" => {
            let v: Value = match ext {
                "yaml" | "yml" => serde_yaml::from_str(text)?,
                "toml" => serde_json::to_value(toml::from_str::<toml::Value>(text)?)?,
                _ => serde_json::from_str(text)?,
            };
            if ext == "ipynb" {
                for (n, cell) in v["cells"]
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("Missing notebook cells"))?
                    .iter()
                    .enumerate()
                {
                    writeln!(
                        out,
                        "{}  {}\n",
                        n + 1,
                        cell["cell_type"].as_str().unwrap_or("cell")
                    )?;
                    match &cell["source"] {
                        Value::Array(lines) => {
                            for line in lines {
                                out.push_str(line.as_str().unwrap_or_default())
                            }
                        }
                        Value::String(s) => out.push_str(s),
                        _ => {}
                    }
                    out.push_str("\n\n");
                }
            } else {
                let mut remaining = 2000;
                outline(&v, "$", 0, &mut remaining, &mut out);
                if remaining == 0 {
                    out.push_str("\nShowing up to 2,000 nodes")
                }
            }
        }
        "xml" | "svg" | "gpx" | "kml" => {
            let doc = roxmltree::Document::parse_with_options(
                text,
                roxmltree::ParsingOptions {
                    nodes_limit: 100_000,
                    ..Default::default()
                },
            )?;
            for (n, node) in doc.descendants().filter(|n| n.is_element()).enumerate() {
                if n == 2000 {
                    out.push_str("… more elements");
                    break;
                }
                write!(
                    out,
                    "{}{}",
                    "  ".repeat(node.ancestors().count().saturating_sub(2).min(24)),
                    node.tag_name().name()
                )?;
                for attr in node.attributes() {
                    write!(out, "  {}={:?}", attr.name(), attr.value())?;
                }
                if let Some(s) = node.text() {
                    write!(out, "  {}", s.trim())?
                }
                out.push('\n');
            }
        }
        "plist" => out = format!("{:#?}", plist::Value::from_reader_xml(text.as_bytes())?),
        "log" | "jsonl" | "ndjson" => {
            let mut invalid = 0;
            let mut rows = 0;
            for (i, line) in text.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                if rows == 2000 {
                    out.push_str("… remaining records omitted\n");
                    break;
                }
                rows += 1;
                match serde_json::from_str::<Value>(line) {
                    Ok(v) => {
                        let string = |key: &str| v[key].as_str().unwrap_or("");
                        let message = string("message");
                        writeln!(
                            out,
                            "{}   {}   {}   {}\n{}\n",
                            i + 1,
                            string("timestamp"),
                            string("level"),
                            string("target"),
                            if message.is_empty() { line } else { message }
                        )?;
                    }
                    Err(_) if ext == "log" => writeln!(out, "{}  {line}", i + 1)?,
                    Err(e) => {
                        invalid += 1;
                        writeln!(out, "Line {}   {e}\n{line}", i + 1)?;
                    }
                }
            }
            out = format!("{rows} records shown · {invalid} malformed\n\n{out}");
        }
        "diff" | "patch" => {
            for line in text
                .lines()
                .filter(|s| s.starts_with("diff ") || s.starts_with("+++ ") || s.starts_with("@@ "))
            {
                writeln!(out, "{line}")?
            }
        }
        "ics" | "vcf" => {
            for line in text.lines().filter(|s| {
                [
                    "SUMMARY",
                    "DTSTART",
                    "DTEND",
                    "LOCATION",
                    "FN",
                    "ORG",
                    "TEL",
                    "EMAIL",
                    "URL",
                    "DESCRIPTION",
                ]
                .iter()
                .any(|k| s.starts_with(*k))
            }) {
                writeln!(out, "{line}")?
            }
        }
        "md" | "markdown" => {
            out = String::from_utf8(crate::export::Export::Plain.convert(ext, text)?)?
        }
        "srt" | "vtt" => out = crate::subtitles::parse(ext, text)?.format_snapshot(),
        "env" => {
            for line in text.lines() {
                if let Some((key, _)) = line.split_once('=') {
                    let key = key.trim().trim_start_matches("export ");
                    if key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                        writeln!(out, "{key}=••••")?
                    }
                }
            }
        }
        _ => out = text.to_owned(),
    }
    Ok(out)
}
fn outline(v: &Value, key: &str, depth: usize, left: &mut usize, out: &mut String) {
    if *left == 0 {
        return;
    }
    *left -= 1;
    let _ = write!(out, "{}{key}  ", "  ".repeat(depth.min(24)));
    match v {
        Value::Array(items) => {
            let _ = writeln!(out, "[{}]", items.len());
            for (i, v) in items.iter().enumerate() {
                if *left == 0 {
                    break;
                }
                outline(v, &i.to_string(), depth + 1, left, out)
            }
        }
        Value::Object(items) => {
            let _ = writeln!(out, "{{{}}}", items.len());
            for (k, v) in items {
                if *left == 0 {
                    break;
                }
                outline(v, k, depth + 1, left, out)
            }
        }
        _ => {
            let _ = writeln!(out, "{v}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        assert!(read("jsonl", "{}\nbad").unwrap().contains("1 malformed"));
        assert!(
            read("xml", "<a><b id='42'/></a>")
                .unwrap()
                .contains("id=\"42\"")
        );
        assert!(
            read("toml", "[project]\nname='demo'")
                .unwrap()
                .contains("demo")
        );
        assert!(read("yaml", "a: [true, false]").unwrap().contains("[2]"));
        assert!(
            read(
                "ipynb",
                r#"{"cells":[{"source":["print(42)"],"outputs":["ignored"]}]}"#
            )
            .unwrap()
            .contains("print(42)")
        );
        assert!(!read("env", "TOKEN=private").unwrap().contains("private"));
        let srt = read("srt", "1\n00:00:01,000 --> 00:00:03,000\n<i>Hello</i>\n").unwrap();
        assert!(srt.contains("SubRip (SRT) · 1 cue"));
        assert!(srt.contains("Hello"));
        let vtt = read("vtt", "WEBVTT\n\n00:01.000 --> 00:02.500\n<v Ana>Hi</v>\n").unwrap();
        assert!(vtt.contains("WebVTT · 1 cue"));
        assert!(vtt.contains("Ana: Hi"));
        assert!(compare("a\n", "b\n").contains("+b"));
    }
}

/// The schema is chosen explicitly and jsonschema is built without HTTP or filesystem resolvers.
pub fn validate_schema(text: &str, schema_text: &str) -> Result<String> {
    let instance: Value =
        serde_json::from_str(text).map_err(|e| anyhow::anyhow!("JSON syntax error — {e}"))?;
    let schema: Value = serde_json::from_str(schema_text)
        .map_err(|e| anyhow::anyhow!("Schema syntax error — {e}"))?;
    let validator = jsonschema::validator_for(&schema)
        .map_err(|e| anyhow::anyhow!("Invalid or unresolved schema — {e}"))?;
    let mut errors = validator.iter_errors(&instance);
    if let Some(error) = errors.next() {
        let path = error.instance_path().to_string();
        let field = if path.is_empty() { "Root" } else { &path };
        return Ok(format!(
            "Schema mismatch at {field} · rule {}",
            error.schema_path()
        ));
    }
    Ok("Matches the selected JSON schema".into())
}

#[test]
fn schema_validation_is_local_and_reports_paths() {
    let schema = r#"{"type":"object","properties":{"n":{"type":"number"}}}"#;
    assert!(
        validate_schema(r#"{"n":3}"#, schema)
            .unwrap()
            .starts_with("Matches")
    );
    assert!(
        validate_schema(r#"{"n":false}"#, schema)
            .unwrap()
            .contains("/n")
    );
    assert!(validate_schema("{}", r#"{"$ref":"https://example.invalid/schema"}"#).is_err());
}
