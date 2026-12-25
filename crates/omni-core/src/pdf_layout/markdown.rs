//! GFM from the layout structure.

use super::{Block, Document, Run};

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' | '~'
        ) {
            out.push('\\');
        }
        if c == '&' {
            out.push_str("&amp;");
        } else {
            out.push(c);
        }
    }
    out
}

/// Stop a paragraph from reading as a heading, list or rule.
fn guard(line: String) -> String {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if line.starts_with(['#', '-', '+', '=']) {
        format!("\\{line}")
    } else if digits > 0 && line[digits..].starts_with(['.', ')']) {
        format!("{}\\{}", &line[..digits], &line[digits..])
    } else {
        line
    }
}

fn styled(run: &Run) -> String {
    let core = run.text.trim();
    if core.is_empty() {
        return run.text.clone();
    }
    let lead = &run.text[..run.text.len() - run.text.trim_start().len()];
    let tail = &run.text[run.text.trim_end().len()..];
    let mut body = if run.mono {
        let fence = if core.contains('`') { "``" } else { "`" };
        format!("{fence}{core}{fence}")
    } else {
        escape(core)
    };
    if run.italic {
        body = format!("*{body}*");
    }
    if run.bold {
        body = format!("**{body}**");
    }
    format!("{lead}{body}{tail}")
}

fn inline(runs: &[Run]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < runs.len() {
        let link = &runs[i].link;
        let end = runs[i..]
            .iter()
            .position(|r| &r.link != link)
            .map_or(runs.len(), |n| i + n);
        let text: String = runs[i..end].iter().map(styled).collect();
        match link {
            Some(uri) => {
                let uri = uri
                    .replace('<', "%3C")
                    .replace('>', "%3E")
                    .replace('\n', "");
                out.push_str(&format!("[{}](<{uri}>)", text.trim()));
                if text.ends_with(' ') {
                    out.push(' ');
                }
            }
            None => out.push_str(&text),
        }
        i = end;
    }
    out.trim().to_owned()
}

fn table(rows: &[Vec<String>]) -> String {
    let line = |row: &[String]| {
        let cells: Vec<String> = row.iter().map(|c| escape(c)).collect();
        format!("| {} |", cells.join(" | "))
    };
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        out.push(line(row));
        if i == 0 {
            out.push(format!("|{}", " --- |".repeat(row.len())));
        }
    }
    out.join("\n")
}

/// Images are not written; the Markdown holds the text.
pub fn to_markdown(document: &Document) -> String {
    let mut out = String::new();
    // Whether the list being written is numbered.
    let mut list: Option<bool> = None;
    for block in &document.blocks {
        let (text, item) = match block {
            Block::Heading { level, runs } => (
                format!("{} {}", "#".repeat(usize::from(*level)), inline(runs)),
                None,
            ),
            Block::Paragraph(runs) => (guard(inline(runs)), None),
            Block::Item {
                ordered,
                number,
                depth,
                runs,
            } => {
                let marker = if *ordered {
                    format!("{number}.")
                } else {
                    "-".into()
                };
                let indent = "    ".repeat(usize::from(*depth));
                // A nested item stays in its parent's list.
                let kind = if *depth > 0 { list } else { None };
                (
                    format!("{indent}{marker} {}", inline(runs)),
                    Some(kind.unwrap_or(*ordered)),
                )
            }
            Block::Code(code) => {
                let mut fence = "```".to_owned();
                while code.contains(&fence) {
                    fence.push('`');
                }
                (format!("{fence}\n{code}\n{fence}"), None)
            }
            Block::Table(rows) => (table(rows), None),
            Block::Image { .. } => continue,
        };
        if !out.is_empty() {
            out.push_str(if item.is_some() && item == list {
                "\n"
            } else {
                "\n\n"
            });
        }
        out.push_str(&text);
        list = item;
    }
    out.push('\n');
    out
}
