//! Delimited-text dialect and encoding conversion, ODS output and CSV merging
//! (#645). Every cell stays text, so leading zeros and embedded newlines
//! survive.

use crate::convert::{FormatId, OptionValue, OptionValues};
use crate::csv::{CsvParse, parse_with_delimiter};
use anyhow::{Result, bail, ensure};

pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CELLS: u64 = 2_000_000;

pub type Rows = Vec<Vec<String>>;

/// BOM first, then strict UTF-8, then Windows-1252 (every byte maps).
pub fn decode(bytes: &[u8]) -> Result<String> {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, broken) = encoding.decode_without_bom_handling(&bytes[bom..]);
        ensure!(!broken, "The file is not valid {}", encoding.name());
        return Ok(text.into_owned());
    }
    Ok(match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => encoding_rs::WINDOWS_1252
            .decode_without_bom_handling(bytes)
            .0
            .into_owned(),
    })
}

/// How a delimited file stores its characters, so that a save writes them
/// back the same way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceEncoding {
    encoding: &'static encoding_rs::Encoding,
    bom: bool,
}

pub type Encoding = &'static encoding_rs::Encoding;

impl SourceEncoding {
    /// What a file that is not Unicode may be read as; the first is assumed.
    pub const CHOICES: [Encoding; 6] = [
        encoding_rs::WINDOWS_1252,
        encoding_rs::MACINTOSH,
        encoding_rs::WINDOWS_1250,
        encoding_rs::WINDOWS_1251,
        encoding_rs::SHIFT_JIS,
        encoding_rs::GB18030,
    ];

    /// Read `bytes`, as `chosen` when they are not Unicode. A UTF-8 byte
    /// order mark stays in the text.
    pub fn read(bytes: &[u8], chosen: Option<Encoding>) -> Result<(String, Self)> {
        let of = |encoding, bom| Self { encoding, bom };
        if let Ok(text) = std::str::from_utf8(bytes) {
            return Ok((text.to_owned(), of(encoding_rs::UTF_8, false)));
        }
        if let Some((encoding, _)) = encoding_rs::Encoding::for_bom(bytes) {
            return Ok((decode(bytes)?, of(encoding, true)));
        }
        ensure!(!bytes.contains(&0), "The file is not text");
        let encoding = chosen.unwrap_or(Self::CHOICES[0]);
        let (text, broken) = encoding.decode_without_bom_handling(bytes);
        ensure!(
            !broken || chosen.is_some(),
            "The file is not valid {}",
            encoding.name()
        );
        Ok((text.into_owned(), of(encoding, false)))
    }

    /// `text` as the file stores it, or why it cannot hold it.
    pub fn write(self, text: &str) -> Result<Vec<u8>> {
        let utf16 = |to_bytes: fn(u16) -> [u8; 2]| {
            (std::iter::once(0xfeff).chain(text.encode_utf16()))
                .flat_map(to_bytes)
                .collect()
        };
        if self.encoding == encoding_rs::UTF_8 {
            return Ok(text.as_bytes().to_vec());
        } else if self.encoding == encoding_rs::UTF_16LE {
            return Ok(utf16(u16::to_le_bytes));
        } else if self.encoding == encoding_rs::UTF_16BE {
            return Ok(utf16(u16::to_be_bytes));
        }
        let (bytes, _, missing) = self.encoding.encode(text);
        if missing {
            let odd = text
                .chars()
                .find(|c| self.encoding.encode(c.encode_utf8(&mut [0; 4])).2);
            bail!(
                "{} cannot store “{}” · remove it or export a UTF-8 copy",
                self.label(),
                odd.unwrap_or('?')
            );
        }
        Ok(bytes.into_owned())
    }

    pub fn is_utf8(self) -> bool {
        self.encoding == encoding_rs::UTF_8
    }

    /// Whether another of [`Self::CHOICES`] could be meant.
    pub fn is_guess(self) -> bool {
        !self.is_utf8() && !self.bom
    }

    pub fn has_bom(self) -> bool {
        self.bom
    }

    pub fn encoding(self) -> Encoding {
        self.encoding
    }

    pub fn label(self) -> &'static str {
        match self.encoding.name() {
            "windows-1252" => "Latin-1 (Windows-1252)",
            "macintosh" => "Mac OS Roman",
            "windows-1250" => "Central European (Windows-1250)",
            "windows-1251" => "Cyrillic (Windows-1251)",
            "Shift_JIS" => "Japanese (Shift_JIS)",
            "gb18030" => "Chinese (GB18030)",
            name => name,
        }
    }
}

/// A pipe-separated header is not one the sniffer knows.
fn sniff_pipe(text: &str) -> Option<char> {
    let first = text.lines().next()?;
    let count = |d| first.matches(d).count();
    let pipes = count('|');
    (pipes > 0 && [',', ';', '\t'].into_iter().all(|d| count(d) < pipes)).then_some('|')
}

/// Records at their own width: the grid's display padding is removed.
pub fn read_table(text: &str, delimiter: Option<char>) -> Result<Rows> {
    let delimiter = delimiter.or_else(|| sniff_pipe(text));
    let table = match parse_with_delimiter(text, MAX_CELLS, delimiter) {
        CsvParse::Table(table) => table,
        CsvParse::TooLarge { .. } => bail!("Table is too large (over 2,000,000 cells)"),
    };
    ensure!(
        table.layout.malformed == 0,
        "{} records have broken quoting; nothing was converted",
        table.layout.malformed
    );
    let mut rows = table.rows;
    for (row, fields) in rows.iter_mut().zip(&table.layout.fields) {
        row.truncate(fields.len());
    }
    Ok(rows)
}

#[inline]
fn build_quote_table(delim: u8) -> [bool; 256] {
    let mut table = [false; 256];
    table[delim as usize] = true;
    table[b'"' as usize] = true;
    table[b'\n' as usize] = true;
    table[b'\r' as usize] = true;
    table
}

#[inline]
fn write_quoted_tail(out: &mut Vec<u8>, bytes: &[u8]) {
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' {
            out.extend_from_slice(&bytes[start..i + 1]);
            out.push(b'"');
            start = i + 1;
        }
    }
    out.extend_from_slice(&bytes[start..]);
}

#[inline]
fn write_quoted_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'"');
    write_quoted_tail(out, bytes);
    out.push(b'"');
}

pub fn write_table(rows: &[Vec<String>], delimiter: char, quote_all: bool, ending: &str) -> String {
    let delim_byte = delimiter.is_ascii().then_some(delimiter as u8);
    let extra = if quote_all { 3 } else { 2 };
    let estimated: usize = rows
        .iter()
        .map(|row| row.iter().map(|cell| cell.len() + extra).sum::<usize>() + ending.len())
        .sum();
    let ending_bytes = ending.as_bytes();
    if let Some(d) = delim_byte {
        let quote_table = build_quote_table(d);
        let mut out: Vec<u8> = Vec::with_capacity(estimated);
        for row in rows {
            // A lone empty cell would otherwise read back as a blank line.
            let lone_empty = row.len() == 1 && row[0].is_empty();
            if quote_all || lone_empty {
                for (i, cell) in row.iter().enumerate() {
                    if i > 0 {
                        out.push(d);
                    }
                    write_quoted_bytes(&mut out, cell.as_bytes());
                }
            } else {
                for (i, cell) in row.iter().enumerate() {
                    if i > 0 {
                        out.push(d);
                    }
                    let bytes = cell.as_bytes();
                    let mut special = None;
                    for (j, &b) in bytes.iter().enumerate() {
                        if quote_table[b as usize] {
                            special = Some((j, b));
                            break;
                        }
                    }
                    if let Some((j, b)) = special {
                        out.push(b'"');
                        out.extend_from_slice(&bytes[..j + 1]);
                        if b == b'"' {
                            out.push(b'"');
                        }
                        write_quoted_tail(&mut out, &bytes[j + 1..]);
                        out.push(b'"');
                    } else {
                        out.extend_from_slice(bytes);
                    }
                }
            }
            out.extend_from_slice(ending_bytes);
        }
        return String::from_utf8(out).expect("delimited table output is valid UTF-8");
    }
    let mut out = String::with_capacity(estimated);
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push(delimiter);
            }
            // A lone empty cell would otherwise read back as a blank line.
            if quote_all
                || (row.len() == 1 && cell.is_empty())
                || cell.contains([delimiter, '"', '\n', '\r'])
            {
                out.push('"');
                let mut rest = cell.as_str();
                while let Some(pos) = memchr::memchr(b'"', rest.as_bytes()) {
                    out.push_str(&rest[..pos]);
                    out.push_str("\"\"");
                    rest = &rest[pos + 1..];
                }
                out.push_str(rest);
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
        out.push_str(ending);
    }
    out
}

pub fn encode(text: &str, encoding: &str) -> Result<Vec<u8>> {
    Ok(match encoding {
        "utf8bom" => [b"\xef\xbb\xbf", text.as_bytes()].concat(),
        "utf16le" => std::iter::once(0xfeffu16)
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect(),
        "windows1252" => {
            let (bytes, _, unmappable) = encoding_rs::WINDOWS_1252.encode(text);
            ensure!(
                !unmappable,
                "Some characters do not exist in Windows-1252. Choose a Unicode encoding"
            );
            bytes.into_owned()
        }
        _ => text.as_bytes().to_vec(),
    })
}

fn delimiter_of(name: &str) -> Option<char> {
    match name {
        "comma" => Some(','),
        "semicolon" => Some(';'),
        "tab" => Some('\t'),
        "pipe" => Some('|'),
        _ => None,
    }
}

/// Convert the bytes of a delimited file to `target` (CSV, TSV or ODS) under
/// the form's `values`.
pub fn convert(
    bytes: &[u8],
    source: FormatId,
    target: FormatId,
    sheet_name: &str,
    values: &OptionValues,
) -> Result<Vec<u8>> {
    ensure!(bytes.len() as u64 <= MAX_BYTES, "File exceeds 64 MiB");
    let text = decode(bytes)?;
    let choice = |key: &str| values.get(key).and_then(OptionValue::as_choice);
    let delimiter = choice("source_delimiter")
        .and_then(delimiter_of)
        .or((source == FormatId::Tsv).then_some('\t'));
    let mut rows = read_table(&text, delimiter)?;
    if values.get("header").and_then(OptionValue::as_bool) == Some(false) && !rows.is_empty() {
        rows.remove(0);
    }
    if target == FormatId::Ods {
        return crate::ods_write::write(&[crate::ods_write::Sheet {
            name: sheet_name.to_owned(),
            rows: rows
                .into_iter()
                .map(|row| row.into_iter().map(crate::ods_write::Cell::Text).collect())
                .collect(),
        }]);
    }
    let fallback = if target == FormatId::Tsv { '\t' } else { ',' };
    let out = write_table(
        &rows,
        choice("delimiter")
            .and_then(delimiter_of)
            .unwrap_or(fallback),
        choice("quote") == Some("all"),
        if choice("csv_line_endings") == Some("crlf") {
            "\r\n"
        } else {
            "\n"
        },
    );
    encode(&out, choice("csv_encoding").unwrap_or("utf8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(pairs: &[(&str, &str)]) -> OptionValues {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), OptionValue::Choice((*v).to_owned())))
            .collect()
    }

    #[test]
    fn dialects_keep_leading_zeros_newlines_and_encodings() {
        let source = "id;note\r\n007;\"a\nb, c\"\r\n008;é\r\n".as_bytes();
        let csv =
            |pairs| convert(source, FormatId::Csv, FormatId::Csv, "s", &values(pairs)).unwrap();
        assert_eq!(csv(&[]), "id,note\n007,\"a\nb, c\"\n008,é\n".as_bytes());
        assert_eq!(
            csv(&[
                ("delimiter", "pipe"),
                ("quote", "all"),
                ("csv_line_endings", "crlf")
            ]),
            "\"id\"|\"note\"\r\n\"007\"|\"a\nb, c\"\r\n\"008\"|\"é\"\r\n".as_bytes()
        );
        assert!(csv(&[("csv_encoding", "utf8bom")]).starts_with(b"\xef\xbb\xbfid,"));
        let latin = csv(&[("csv_encoding", "windows1252")]);
        assert!(latin.ends_with(b"008,\xe9\n"));
        let wide = csv(&[("csv_encoding", "utf16le")]);
        assert!(wide.starts_with(b"\xff\xfei\0"));
        // Both legacy encodings read back.
        for bytes in [latin, wide] {
            assert_eq!(
                convert(&bytes, FormatId::Csv, FormatId::Csv, "s", &values(&[])).unwrap(),
                csv(&[])
            );
        }
    }

    #[test]
    fn short_rows_pipes_and_header_removal() {
        let out = convert(
            b"h|i\n1\n2|3\n",
            FormatId::Csv,
            FormatId::Tsv,
            "s",
            &[("header".to_owned(), OptionValue::Bool(false))]
                .into_iter()
                .map(|(k, v)| (k.into(), v))
                .collect(),
        )
        .unwrap();
        assert_eq!(out, b"1\n2\t3\n");
    }

    #[test]
    fn unmappable_characters_and_broken_quoting_are_refused() {
        let none = OptionValues::new();
        let latin = values(&[("csv_encoding", "windows1252")]);
        assert!(convert("a,日".as_bytes(), FormatId::Csv, FormatId::Csv, "s", &latin).is_err());
        assert!(convert(b"a,\"b\n", FormatId::Csv, FormatId::Csv, "s", &none).is_err());
    }
}

/// Whether `paths` can be merged into one workbook: two or more delimited
/// files or spreadsheets. Extension-only, so menus can call it freely.
pub fn merge_applicable(paths: &[std::path::PathBuf]) -> bool {
    paths.len() >= 2
        && paths.iter().all(|path| {
            path.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    ["csv", "tsv", "xlsx", "xlsm", "xls", "xlsb", "ods"]
                        .iter()
                        .any(|known| ext.eq_ignore_ascii_case(known))
                })
        })
}

#[cfg(test)]
mod merge_tests {
    #[test]
    fn merging_needs_two_tables() {
        let paths = |names: &[&str]| names.iter().map(Into::into).collect::<Vec<_>>();
        assert!(super::merge_applicable(&paths(&["a.csv", "b.XLSX"])));
        assert!(!super::merge_applicable(&paths(&["a.csv"])));
        assert!(!super::merge_applicable(&paths(&["a.csv", "b.txt"])));
    }
}
