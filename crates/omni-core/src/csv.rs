//! Pure, GPUI-free delimiter-separated-text parser with RFC 4180 quoting:
//! text in, rectangular rows of cells out. No UI types, no I/O, no
//! third-party dependency. Delimiter sniffing is content-driven (comma,
//! semicolon or tab, counted outside quoted regions), so the same routine
//! serves CSV and TSV and a semicolon-delimited `.csv` still columns
//! correctly.

/// The delimiter candidates sniffing counts, in tie-break priority order.
const CANDIDATES: [char; 3] = [',', ';', '\t'];

/// A sentinel meaning "no delimiter present": every line is one cell.
const NO_DELIMITER: char = '\u{0}';

/// A parsed table: rectangular rows (padded to the widest row) and the
/// delimiter the sniffer chose.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CsvTable {
    pub rows: Vec<Vec<String>>,
    pub delimiter: char,
    pub layout: CsvLayout,
}

/// The parse outcome: a table, or the too-large verdict when the cell count
/// passes `max_cells` — the same boundary semantics the spreadsheet path
/// applies (`>` the cap rejects, exactly at the cap is allowed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsvParse {
    Table(CsvTable),
    TooLarge { cells: u64 },
}

/// Count delimiter candidates outside quoted regions; the most frequent
/// wins (ties break in [`CANDIDATES`] order). A text containing none of
/// them parses as a single column.
///
/// Byte scan: every candidate and the quote character are ASCII, and a
/// multi-byte scalar's bytes are never ASCII, so quote regions found
/// byte-wise are exactly the regions a `char` walk would find.
fn sniff(text: &str) -> char {
    let bytes = text.as_bytes();
    let mut counts = [0usize; 3];
    let mut in_quotes = false;
    let mut index = 0usize;
    while index < bytes.len() {
        let b = bytes[index];
        if b == b'"' {
            // A doubled quote is a literal, not a region toggle.
            if bytes.get(index + 1) == Some(&b'"') {
                index += 1;
            } else {
                in_quotes = !in_quotes;
            }
        } else if !in_quotes {
            // The three candidates are single-byte ASCII and distinct.
            match b {
                b',' => counts[0] += 1,
                b';' => counts[1] += 1,
                b'\t' => counts[2] += 1,
                _ => {}
            }
        }
        index += 1;
    }
    let mut best = 0usize;
    for (position, count) in counts.iter().enumerate() {
        if *count > counts[best] {
            best = position;
        }
    }
    if counts[best] == 0 {
        NO_DELIMITER
    } else {
        CANDIDATES[best]
    }
}

/// A record's fields are byte ranges in the original source, without the
/// separator, BOM or record ending. Padding is display-only.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CsvLayout {
    pub fields: Vec<Vec<std::ops::Range<usize>>>,
    pub malformed: usize,
    pub quoted: usize,
    pub embedded_tabs: usize,
    pub empty: usize,
    pub endings: [usize; 3], // LF, CRLF, CR
}

impl CsvLayout {
    /// Preserve each untouched field's original spelling. Extend a short row
    /// only as far as an edit requires, never to the padded grid width.
    pub fn record<'a>(
        &self,
        source: &str,
        row: usize,
        delimiter: char,
        width: usize,
        value: impl Fn(usize) -> (&'a str, &'a str),
    ) -> String {
        let fields = &self.fields[row];
        let end = (fields.len()..width)
            .rev()
            .find(|&c| !value(c).1.is_empty())
            .map_or(fields.len(), |c| c + 1);
        let mut out = String::new();
        for c in 0..end {
            if c != 0 {
                out.push(delimiter);
            }
            let (before, after) = value(c);
            let raw = fields.get(c).map_or("", |span| &source[span.clone()]);
            if before == after {
                out.push_str(raw);
            } else {
                // Quote other sniff candidates too, so an edit cannot change
                // the detected dialect when the file is reopened.
                write_field(
                    &mut out,
                    after,
                    delimiter,
                    raw.starts_with('"')
                        || after.contains(CANDIDATES)
                        || after.starts_with('\u{feff}')
                        || (end == 1 && after.is_empty()),
                );
            }
        }
        out
    }

    pub fn serialize<'a>(
        &self,
        source: &str,
        delimiter: char,
        width: usize,
        value: impl Fn(usize, usize) -> (&'a str, &'a str),
    ) -> String {
        let mut out = String::with_capacity(source.len());
        let mut from = 0;
        for (r, fields) in self.fields.iter().enumerate() {
            out.push_str(&source[from..fields[0].start]);
            out.push_str(&self.record(source, r, delimiter, width, |c| value(r, c)));
            from = fields.last().unwrap().end;
        }
        out.push_str(&source[from..]);
        out
    }
}

pub fn parse(text: &str, max_cells: u64) -> CsvParse {
    parse_with_delimiter(text, max_cells, None)
}

/// Explicit delimiter is also used for clipboard TSV, where embedded
/// commas and semicolons have no bearing on the format.
pub fn parse_with_delimiter(text: &str, max_cells: u64, delimiter: Option<char>) -> CsvParse {
    let bytes = text.as_bytes();
    let mut pos = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let delimiter = delimiter
        .filter(|d| CANDIDATES.contains(d))
        .unwrap_or_else(|| sniff(&text[pos..]));
    let mut rows = Vec::new();
    let mut layout = CsvLayout::default();
    let mut count = 0u64;
    let mut widest = 0;
    while pos < bytes.len() {
        let mut row = Vec::new();
        let mut fields = Vec::new();
        let mut malformed = false;
        loop {
            let start = pos;
            let quoted = bytes.get(pos) == Some(&b'"');
            let mut end = start;
            if quoted {
                layout.quoted += 1;
                pos += 1;
                loop {
                    match bytes.get(pos) {
                        Some(b'"') if bytes.get(pos + 1) == Some(&b'"') => pos += 2,
                        Some(b'"') => {
                            end = pos;
                            pos += 1;
                            break;
                        }
                        Some(_) => pos += 1,
                        None => {
                            end = pos;
                            malformed = true;
                            break;
                        }
                    }
                }
            }
            let tail = pos;
            while pos < bytes.len()
                && !matches!(bytes[pos], b'\n' | b'\r')
                && (delimiter == NO_DELIMITER || bytes[pos] != delimiter as u8)
            {
                pos += 1;
            }
            count += 1;
            if count <= max_cells {
                let value = if quoted {
                    malformed |= tail != pos;
                    let mut s = text[start + 1..end].replace("\"\"", "\"");
                    s.push_str(&text[tail..pos]);
                    s
                } else {
                    text[start..pos].to_owned()
                };
                layout.empty += usize::from(value.is_empty());
                layout.embedded_tabs += value.matches('\t').count();
                fields.push(start..pos);
                row.push(value);
            }
            match bytes.get(pos) {
                Some(b'\r') if bytes.get(pos + 1) == Some(&b'\n') => {
                    layout.endings[1] += 1;
                    pos += 2;
                    break;
                }
                Some(b'\r') => {
                    layout.endings[2] += 1;
                    pos += 1;
                    break;
                }
                Some(b'\n') => {
                    layout.endings[0] += 1;
                    pos += 1;
                    break;
                }
                None => break,
                _ => pos += 1,
            }
        }
        if count <= max_cells {
            widest = widest.max(row.len());
            rows.push(row);
            layout.fields.push(fields);
            layout.malformed += usize::from(malformed);
        }
    }
    let cells = count.max((rows.len() as u64).saturating_mul(widest as u64));
    if cells > max_cells {
        return CsvParse::TooLarge { cells };
    }
    for row in &mut rows {
        row.resize(widest, String::new());
    }
    CsvParse::Table(CsvTable {
        rows,
        layout,
        delimiter: if delimiter == NO_DELIMITER {
            ','
        } else {
            delimiter
        },
    })
}

fn write_field(out: &mut String, cell: &str, delimiter: char, quote: bool) {
    if quote || cell.contains([delimiter, '"', '\n', '\r']) {
        out.push('"');
        out.push_str(&cell.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(cell);
    }
}

/// Serialize a 2D sheet of strings as RFC 4180 delimited text (comma, semicolon, or tab).
pub fn serialize_delimited(rows: &[Vec<String>], delimiter: char) -> String {
    let mut out = String::new();
    for (r_idx, row) in rows.iter().enumerate() {
        if r_idx > 0 {
            out.push('\n');
        }
        for (c_idx, cell) in row.iter().enumerate() {
            if c_idx > 0 {
                out.push(delimiter);
            }
            // A single empty cell must survive clipboard consumers that strip
            // the final line ending. Keep a literal BOM inside the first field.
            let quote = (row.len() == 1 && cell.is_empty())
                || (r_idx == 0 && c_idx == 0 && cell.starts_with('\u{feff}'));
            write_field(&mut out, cell, delimiter, quote);
        }
    }
    if !rows.is_empty() {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialize_delimited_handles_rfc4180_quoting() {
        let rows = vec![
            vec!["Name".into(), "Notes".into()],
            vec!["Widget".into(), "a, \"b\"\nc".into()],
        ];
        let csv = serialize_delimited(&rows, ',');
        assert_eq!(csv, "Name,Notes\nWidget,\"a, \"\"b\"\"\nc\"\n");

        let tsv = serialize_delimited(&rows, '\t');
        assert_eq!(tsv, "Name\tNotes\nWidget\t\"a, \"\"b\"\"\nc\"\n");
    }

    fn table(text: &str) -> CsvTable {
        match parse(text, u64::MAX) {
            CsvParse::Table(t) => t,
            CsvParse::TooLarge { cells } => panic!("unexpected TooLarge ({cells})"),
        }
    }

    #[test]
    fn comma_semicolon_and_tab_each_win_in_turn() {
        assert_eq!(table("a,b\nc,d").delimiter, ',');
        assert_eq!(table("a;b\nc;d").delimiter, ';');
        assert_eq!(table("a\tb\nc\td").delimiter, '\t');
        // A semicolon-heavy file still columns on its own winner.
        assert_eq!(table("x;y;z\n1;2;3").delimiter, ';');
    }

    #[test]
    fn quoted_delimiter_heavy_column_does_not_fool_sniffing() {
        // Three semicolons live inside quotes; the comma outside wins.
        let t = table("name,role\n\"smith;john;jr\",engineer\n");
        assert_eq!(t.delimiter, ',');
        assert_eq!(t.rows[1], vec!["smith;john;jr", "engineer"]);
    }

    #[test]
    fn none_present_parses_as_single_column() {
        let t = table("just one long line\nand another\n");
        assert_eq!(t.delimiter, ',');
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[0], vec!["just one long line"]);
        assert_eq!(t.rows[1], vec!["and another"]);
    }

    #[test]
    fn doubled_quotes_unescape_to_one_quote() {
        let t = table("\"He said \"\"hi\"\" to me\"\n");
        assert_eq!(t.rows[0], vec!["He said \"hi\" to me"]);
    }

    #[test]
    fn delimiters_and_line_breaks_inside_quotes_stay_one_cell_one_row() {
        let t = table("\"a,b\",\"line1\nline2\"\nnext,row\n");
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[0], vec!["a,b", "line1\nline2"]);
        assert_eq!(t.rows[1], vec!["next", "row"]);
    }

    #[test]
    fn a_leading_utf8_bom_is_stripped() {
        let t = table("\u{feff}a,b\nc,d\n");
        assert_eq!(t.rows[0], vec!["a", "b"]);
    }

    #[test]
    fn crlf_bare_cr_and_lf_all_terminate_records() {
        let crlf = table("a,b\r\nc,d\r\n");
        assert_eq!(crlf.rows.len(), 2);
        let cr = table("a,b\rc,d\r");
        assert_eq!(cr.rows.len(), 2);
        assert_eq!(cr.rows[1], vec!["c", "d"]);
        let lf = table("a,b\nc,d\n");
        assert_eq!(lf.rows.len(), 2);
        // No trailing break: the last line still closes.
        let none = table("a,b\nc,d");
        assert_eq!(none.rows.len(), 2);
    }

    #[test]
    fn ragged_rows_pad_to_the_widest_row() {
        let t = table("a,b,c\none\ntwo,three\n");
        assert_eq!(
            t.rows,
            vec![
                vec!["a", "b", "c"],
                vec!["one", "", ""],
                vec!["two", "three", ""],
            ]
        );
    }

    #[test]
    fn cell_cap_rejects_past_and_allows_exactly_at() {
        // 6 cells: past a cap of 5 rejects with the count.
        match parse("a,b,c\n1,2,3\n", 5) {
            CsvParse::TooLarge { cells } => assert_eq!(cells, 6),
            _ => panic!("past the cap must reject"),
        }
        // Exactly 6 cells at a cap of 6 parses.
        match parse("a,b,c\n1,2,3\n", 6) {
            CsvParse::Table(t) => assert_eq!(t.rows.len(), 2),
            CsvParse::TooLarge { cells } => panic!("at the cap must parse ({cells})"),
        }
    }

    #[test]
    fn empty_input_yields_zero_rows() {
        let t = table("");
        assert!(t.rows.is_empty());
    }
}

#[cfg(test)]
mod fidelity_tests {
    use super::*;
    #[test]
    fn preserves_source_quoting_and_mixed_endings_until_edited() {
        let source = "\u{feff}\"id\";name;x\r\n00123;\"some\ntext\"\nlast";
        let CsvParse::Table(t) = parse(source, 9) else {
            panic!()
        };
        let save = |changes: bool| {
            t.layout.serialize(source, t.delimiter, 3, |r, c| {
                let before = &t.rows[r][c][..];
                (
                    before,
                    match (changes, r, c) {
                        (true, 1, 1) => "new;\"value\"",
                        (true, 2, 2) => "end",
                        _ => before,
                    },
                )
            })
        };
        assert_eq!(save(false), source);
        assert_eq!(
            save(true),
            "\u{feff}\"id\";name;x\r\n00123;\"new;\"\"value\"\"\"\nlast;;end"
        );
        assert_eq!(t.layout.endings, [1, 1, 0]);
        assert_eq!(t.layout.malformed, 0);
    }

    #[test]
    fn caps_padded_area_and_flags_malformed_records() {
        assert_eq!(parse("a,b,c\nx\ny", 6), CsvParse::TooLarge { cells: 9 });
        let CsvParse::Table(t) = parse_with_delimiter("x,y,z\t\"oops", 2, Some('\t')) else {
            panic!()
        };
        assert_eq!(t.layout.malformed, 1);
        assert_eq!(t.rows[0], ["x,y,z", "oops"]);
    }

    #[test]
    fn clipboard_keeps_last_empty_record_and_literal_bom() {
        let rows = vec![vec!["\u{feff}literal".to_owned()], vec![String::new()]];
        let encoded = serialize_delimited(&rows, '\t');
        let CsvParse::Table(table) =
            parse_with_delimiter(encoded.trim_end_matches('\n'), 2, Some('\t'))
        else {
            panic!()
        };
        assert_eq!(table.rows, rows);
    }
}
