use super::*;
use std::fmt::Write as _;

/// Encode a complete shared model as ASCII RTF. Non-ASCII characters use
/// signed UTF-16 units with one fallback byte per unit.
pub fn write_rtf(model: &Document) -> Result<String> {
    let mut body = String::new();
    let mut colors = Vec::new();
    let mut numbers = [0; MAX_LIST_DEPTH as usize + 1];
    let mut lists = false;
    for block in &model.blocks {
        let list = match block {
            Block::Paragraph(p) => p.list,
            _ => None,
        };
        if list.is_none() {
            numbers.fill(0);
        }
        if let Block::Table { rows, .. } = block {
            for row in rows {
                body.push_str(r"\trowd");
                for i in 1..=row.len() {
                    write!(body, r"\cellx{}", 9000 * i / row.len())?;
                }
                for cell in row {
                    for (index, p) in cell.paragraphs.iter().enumerate() {
                        body.push_str(r"\pard\intbl");
                        runs(&mut body, &p.runs, &mut colors)?;
                        if index + 1 < cell.paragraphs.len() || p.runs.is_empty() {
                            body.push_str(r"\par");
                        }
                    }
                    body.push_str(r"\cell");
                }
                body.push_str(r"\row");
            }
            continue;
        }
        body.push_str(r"\pard");
        if let Block::Heading { level, .. } = block {
            ensure!(*level <= 6, "Unsupported RTF heading level");
            write!(body, r"\s{}", if *level == 0 { 7 } else { *level })?;
        }
        if let Some(ListMark { kind, depth }) = list {
            ensure!(depth <= MAX_LIST_DEPTH, "Unsupported RTF list depth");
            lists = true;
            let index = depth as usize;
            numbers[index + 1..].fill(0);
            let (id, marker) = match kind {
                ListKind::Ordered => {
                    numbers[index] += 1;
                    (1, format!("{}.", numbers[index]))
                }
                ListKind::Bullet => {
                    numbers[index] = 0;
                    (2, r"\u8226?".into())
                }
            };
            write!(body, r"\ls{id}\ilvl{depth}{{\listtext {marker}\tab}}")?;
        }
        runs(
            &mut body,
            block
                .runs()
                .ok_or_else(|| anyhow::anyhow!("RTF cannot store image frames"))?,
            &mut colors,
        )?;
        body.push_str("\\par\n");
    }

    let mut out = String::from(r"{\rtf1\ansi\deff0\uc1{\fonttbl{\f0\fnil Helvetica;}}{\colortbl;");
    for [r, g, b] in colors {
        write!(out, r"\red{r}\green{g}\blue{b};")?;
    }
    out.push_str(r"}{\stylesheet{\s0 Normal;}{\s7 Title;}");
    for level in 1..=6 {
        write!(
            out,
            r"{{\s{level}\outlinelevel{} Heading {level};}}",
            level - 1
        )?;
    }
    out.push('}');
    if lists {
        list_tables(&mut out)?;
    }
    out.push_str(&body);
    out.push('}');
    ensure!(out.len() <= MAX_BYTES, "RTF exceeds the reader size limit");
    Ok(out)
}

// Modern readers use the level definitions; older ones see the literal
// marker in each paragraph. Each level numbers itself independently.
fn list_tables(out: &mut String) -> Result<()> {
    out.push_str(r"{\*\listtable");
    for (id, format) in [(1, 0), (2, 23)] {
        write!(out, r"{{\list\listtemplateid{id}")?;
        for depth in 0..=MAX_LIST_DEPTH {
            write!(out, r"{{\listlevel\levelnfc{format}\levelstartat1")?;
            if id == 1 {
                write!(
                    out,
                    r"{{\leveltext\'02\'{depth:02x}.;}}{{\levelnumbers\'01;}}"
                )?;
            } else {
                out.push_str(r"{\leveltext\'01\u8226?;}{\levelnumbers;}");
            }
            write!(out, r"\fi-360\li{}}}", (depth as usize + 1) * 720)?;
        }
        write!(out, r"\listid{id}}}")?;
    }
    out.push_str(r"}{\*\listoverridetable");
    for id in 1..=2 {
        write!(
            out,
            r"{{\listoverride\listid{id}\listoverridecount0\ls{id}}}"
        )?;
    }
    out.push('}');
    Ok(())
}

fn runs(out: &mut String, runs: &[Run], colors: &mut Vec<[u8; 3]>) -> Result<()> {
    if let Some(align) = runs.iter().find_map(|run| run.style().align) {
        out.push_str(match align {
            Align::Left => r"\ql",
            Align::Right => r"\qr",
            Align::Center => r"\qc",
            Align::Justify => r"\qj",
        });
    }
    for Run::Span { text, style } in runs {
        if let Some(url) = &style.link {
            ensure!(
                link_target(&format!("HYPERLINK \"{url}\"")).as_ref() == Some(url)
                    && !url.chars().any(char::is_control),
                "Invalid RTF web link"
            );
            out.push_str(r#"{\field{\*\fldinst HYPERLINK ""#);
            escape(out, url)?;
            out.push_str(r#""}{\fldrslt "#);
        }
        out.push_str(r"{\plain");
        for (enabled, word) in [
            (style.bold, r"\b"),
            (style.italic, r"\i"),
            (style.underline, r"\ul"),
            (style.strikethrough, r"\strike"),
        ] {
            if enabled {
                out.push_str(word);
            }
        }
        if let Some(size) = style.size {
            ensure!(
                size > 0 && size % 50 == 0,
                "RTF sizes require whole half-points"
            );
            write!(out, r"\fs{}", size / 50)?;
        }
        if let Some(rgb) = style.color {
            let index = colors
                .iter()
                .position(|color| *color == rgb)
                .unwrap_or_else(|| {
                    colors.push(rgb);
                    colors.len() - 1
                });
            write!(out, r"\cf{}", index + 1)?;
        }
        out.push(' ');
        escape(out, text)?;
        out.push('}');
        if style.link.is_some() {
            out.push_str("}}");
        }
    }
    Ok(())
}

fn escape(out: &mut String, text: &str) -> Result<()> {
    for ch in text.chars() {
        match ch {
            '\\' | '{' | '}' => {
                out.push('\\');
                out.push(ch);
            }
            '\t' => out.push_str(r"\tab "),
            '\n' => out.push_str(r"\line "),
            c if c.is_control() => anyhow::bail!("Unsupported RTF control character"),
            c if c.is_ascii() => out.push(c),
            c => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    write!(out, r"\u{}?", *unit as i16)?;
                }
            }
        }
    }
    Ok(())
}
