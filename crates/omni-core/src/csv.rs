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

/// Parse delimiter-separated text into a rectangular table under the cell
/// cap. A leading UTF-8 BOM is stripped; CRLF, bare CR and LF all
/// terminate records; a quoted field may contain delimiters and line
/// breaks and a doubled quote unescapes to one quote character; rows are
/// padded to the widest row with empty cells. An empty input yields zero
/// rows.
///
/// The scanner runs on bytes and materializes each field by copying its
/// source slices once, instead of decoding and pushing one `char` at a
/// time. Delimiters, quotes and line breaks are all ASCII, so field
/// boundaries in byte space are exactly the boundaries a `char` walk
/// would find, and slicing between them is always valid UTF-8.
pub fn parse(text: &str, max_cells: u64) -> CsvParse {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let delimiter = sniff(text);
    let delim_byte = if delimiter == NO_DELIMITER {
        None
    } else {
        Some(delimiter as u8)
    };
    let bytes = text.as_bytes();

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut cells: u64 = 0;
    // Field states: unquoted from start, unquoted continuing, inside
    // quotes, and right after a quote inside quotes.
    #[derive(PartialEq)]
    enum St {
        FieldStart,
        Field,
        Quoted,
        QuoteInQuoted,
    }
    let mut st = St::FieldStart;
    let mut counting_only = false;

    // Copy `text[from..to]` into the field. Byte offsets only ever stop
    // at ASCII special bytes or run to the end, and ASCII bytes are always
    // char boundaries, so the slice is a valid `str` slice. Skipped while
    // counting only, mirroring the original guarded per-char push.
    let push_slice = |field: &mut String, counting_only: bool, from: usize, to: usize| {
        if !counting_only && from < to {
            field.push_str(&text[from..to]);
        }
    };

    let flush_delim =
        |counting_only: bool, row: &mut Vec<String>, field: &mut String, cells: &mut u64| {
            if !counting_only {
                row.push(std::mem::take(field));
            }
            *cells += 1;
        };
    let flush_break = |counting_only: bool,
                       rows: &mut Vec<Vec<String>>,
                       row: &mut Vec<String>,
                       field: &mut String,
                       cells: &mut u64| {
        if !counting_only {
            row.push(std::mem::take(field));
            rows.push(std::mem::take(row));
        }
        *cells += 1;
    };

    let mut index = 0usize;
    let mut run_start = 0usize;
    while index < bytes.len() {
        let b = bytes[index];
        match st {
            St::FieldStart | St::Field => {
                if b == b'"' && st == St::FieldStart {
                    st = St::Quoted;
                    run_start = index + 1;
                    index += 1;
                } else if Some(b) == delim_byte {
                    push_slice(&mut field, counting_only, run_start, index);
                    flush_delim(counting_only, &mut row, &mut field, &mut cells);
                    st = St::FieldStart;
                    index += 1;
                    run_start = index;
                } else if b == b'\n' || b == b'\r' {
                    push_slice(&mut field, counting_only, run_start, index);
                    // CRLF is one break: swallow the LF after a bare CR.
                    if b == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                        index += 1;
                    }
                    flush_break(counting_only, &mut rows, &mut row, &mut field, &mut cells);
                    st = St::FieldStart;
                    index += 1;
                    run_start = index;
                } else {
                    // Ordinary byte: consume the whole plain run in one
                    // tight inner loop; runs stop only at delimiters and
                    // record breaks (a quote is ordinary content once a
                    // field is open).
                    index += 1;
                    st = St::Field;
                    while index < bytes.len() {
                        let b = bytes[index];
                        if b == b'\n' || b == b'\r' || Some(b) == delim_byte {
                            break;
                        }
                        index += 1;
                    }
                }
            }
            St::Quoted => {
                if b == b'"' {
                    push_slice(&mut field, counting_only, run_start, index);
                    st = St::QuoteInQuoted;
                    index += 1;
                    run_start = index;
                } else {
                    // Ordinary byte inside quotes: run to the closing
                    // quote; delimiters and breaks are content here.
                    index += 1;
                    while index < bytes.len() && bytes[index] != b'"' {
                        index += 1;
                    }
                }
            }
            St::QuoteInQuoted => {
                if b == b'"' {
                    // A doubled quote unescapes to one quote character.
                    push_slice(&mut field, counting_only, run_start, index);
                    if !counting_only {
                        field.push('"');
                    }
                    st = St::Quoted;
                    index += 1;
                    run_start = index;
                } else if Some(b) == delim_byte {
                    push_slice(&mut field, counting_only, run_start, index);
                    flush_delim(counting_only, &mut row, &mut field, &mut cells);
                    st = St::FieldStart;
                    index += 1;
                    run_start = index;
                } else if b == b'\n' || b == b'\r' {
                    push_slice(&mut field, counting_only, run_start, index);
                    // CRLF is one break: swallow the LF after a bare CR.
                    if b == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                        index += 1;
                    }
                    flush_break(counting_only, &mut rows, &mut row, &mut field, &mut cells);
                    st = St::FieldStart;
                    index += 1;
                    run_start = index;
                } else {
                    // Content after the closing quote joins the field.
                    index += 1;
                    st = St::Field;
                }
            }
        }
        if cells > max_cells && !counting_only {
            // Past the cap: keep walking to report the exact total (the
            // workbook path reports the true count too), but stop
            // materializing strings.
            counting_only = true;
            rows.clear();
            row.clear();
            field.clear();
        }
    }
    // Tail: whatever plain characters the last run still holds.
    push_slice(&mut field, counting_only, run_start, bytes.len());
    // The final field/record when the text does not end with a break; an
    // empty trailing field still closes the last row.
    if st != St::FieldStart || !field.is_empty() || !row.is_empty() {
        row.push(std::mem::take(&mut field));
        cells += 1;
        rows.push(row);
    }
    if cells > max_cells {
        return CsvParse::TooLarge { cells };
    }
    let widest = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    for r in &mut rows {
        r.resize(widest, String::new());
    }
    CsvParse::Table(CsvTable {
        rows,
        delimiter: if delimiter == NO_DELIMITER {
            ','
        } else {
            delimiter
        },
    })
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
            let needs_quotes = cell.contains(delimiter)
                || cell.contains('"')
                || cell.contains('\n')
                || cell.contains('\r');
            if needs_quotes {
                out.push('"');
                for ch in cell.chars() {
                    if ch == '"' {
                        out.push('"');
                    }
                    out.push(ch);
                }
                out.push('"');
            } else {
                out.push_str(cell);
            }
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
