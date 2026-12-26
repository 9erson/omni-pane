//! Rows and columns a workbook hides, which calamine does not report. PDF
//! export leaves them out.

use std::collections::BTreeSet;
use std::io::{BufReader, Read, Seek};
use std::ops::Range;
use std::path::Path;

use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

/// A cap on one worksheet part, so a crafted archive cannot exhaust memory.
const MAX_PART_BYTES: u64 = 512 << 20;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Hidden {
    /// Absolute zero-based indices.
    pub rows: BTreeSet<u32>,
    pub cols: BTreeSet<u32>,
}

/// What `sheet` hides within `rows` × `cols`; `None` when this file format
/// or this file cannot say.
pub(super) fn read(path: &Path, sheet: &str, rows: Range<u32>, cols: Range<u32>) -> Option<Hidden> {
    let extension = path.extension()?.to_ascii_lowercase();
    let file = std::fs::File::open(path).ok()?;
    let extension = extension.to_str()?;
    if extension == "xls" {
        return xls(file, sheet, rows, cols);
    }
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).ok()?;
    match extension {
        "xlsx" | "xlsm" => xlsx(&mut archive, sheet, rows, cols),
        "xlsb" => xlsb(&mut archive, sheet, rows, cols),
        "ods" => ods(&mut archive, sheet, rows, cols),
        _ => None,
    }
}

fn le16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// The BIFF record at `*at`, as `(type, data)`.
fn biff<'a>(stream: &'a [u8], at: &mut usize) -> Option<(u16, &'a [u8])> {
    let kind = le16(stream, *at)?;
    let length = usize::from(le16(stream, *at + 2)?);
    let data = stream.get(*at + 4..*at + 4 + length)?;
    *at += 4 + length;
    Some((kind, data))
}

/// A `.xls` workbook (BIFF5 or BIFF8 in an OLE container).
fn xls(file: std::fs::File, sheet: &str, rows: Range<u32>, cols: Range<u32>) -> Option<Hidden> {
    let mut container = cfb::CompoundFile::open(BufReader::new(file)).ok()?;
    let name = ["/Workbook", "/Book"]
        .into_iter()
        .find(|name| container.is_stream(name))?;
    let mut stream = Vec::new();
    container
        .open_stream(name)
        .ok()?
        .take(MAX_PART_BYTES + 1)
        .read_to_end(&mut stream)
        .ok()?;
    if stream.len() as u64 > MAX_PART_BYTES {
        return None;
    }

    // The globals name each sheet and say where its records start.
    let (mut at, mut start, mut biff8) = (0, None, true);
    while let Some((kind, data)) = biff(&stream, &mut at) {
        match kind {
            0x0809 => biff8 = le16(data, 0) == Some(0x0600),
            0x0085 => {
                let length = usize::from(*data.get(6)?);
                let found: String = if !biff8 {
                    data.get(7..7 + length)?
                        .iter()
                        .map(|&b| b as char)
                        .collect()
                } else if data.get(7)? & 1 == 0 {
                    data.get(8..8 + length)?
                        .iter()
                        .map(|&b| b as char)
                        .collect()
                } else {
                    let units: Vec<u16> = data
                        .get(8..8 + 2 * length)?
                        .chunks_exact(2)
                        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                        .collect();
                    String::from_utf16_lossy(&units)
                };
                if found == sheet {
                    start = Some(le32(data, 0)? as usize);
                }
            }
            0x000a => break,
            _ => {}
        }
    }

    let mut hidden = Hidden::default();
    let (mut at, mut depth, mut default_hidden) = (start?, 0u32, false);
    let mut shown = BTreeSet::new();
    loop {
        let (kind, data) = biff(&stream, &mut at)?;
        match kind {
            // A chart nests its own BOF … EOF inside the sheet's.
            0x0809 => depth += 1,
            0x000a if depth <= 1 => break,
            0x000a => depth -= 1,
            _ if depth != 1 => {}
            0x0225 => default_hidden = le16(data, 0)? & 0x2 != 0,
            0x007d => {
                let (first, last) = (u32::from(le16(data, 0)?), u32::from(le16(data, 2)?));
                if le16(data, 8)? & 0x1 != 0 || le16(data, 4)? == 0 {
                    insert(
                        &mut hidden.cols,
                        first,
                        (last + 1).saturating_sub(first),
                        &cols,
                    );
                }
            }
            0x0208 => {
                let row = u32::from(le16(data, 0)?);
                if data.get(12)? & 0x20 != 0 || le16(data, 6)? & 0x7fff == 0 {
                    insert(&mut hidden.rows, row, 1, &rows);
                } else {
                    shown.insert(row);
                }
            }
            _ => {}
        }
    }
    if default_hidden {
        hidden.rows.extend(rows.filter(|r| !shown.contains(r)));
    }
    Some(hidden)
}

/// The BIFF12 record at `*at`: type and length are both little-endian
/// base-128.
fn biff12<'a>(part: &'a [u8], at: &mut usize) -> Option<(u32, &'a [u8])> {
    let mut number = |most: u32| {
        let mut value = 0u32;
        for i in 0..most {
            let byte = *part.get(*at)?;
            *at += 1;
            value |= u32::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                break;
            }
        }
        Some(value)
    };
    let kind = number(2)?;
    let length = number(4)? as usize;
    let data = part.get(*at..at.checked_add(length)?)?;
    *at += length;
    Some((kind, data))
}

/// A length-prefixed UTF-16 string at `*at`.
fn wide_string(data: &[u8], at: &mut usize) -> Option<String> {
    let length = le32(data, *at)? as usize;
    let end = length.checked_mul(2)?.checked_add(*at + 4)?;
    let units: Vec<u16> = data
        .get(*at + 4..end)?
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    *at = end;
    Some(String::from_utf16_lossy(&units))
}

fn xlsb<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    sheet: &str,
    rows: Range<u32>,
    cols: Range<u32>,
) -> Option<Hidden> {
    let workbook = part(archive, "xl/workbook.bin")?;
    let (mut at, mut id) = (0, None);
    while let Some((kind, data)) = biff12(&workbook, &mut at) {
        // BrtBundleSh: state, tab id, relationship id, name.
        if kind == 156 {
            let mut at = 8;
            let found = wide_string(data, &mut at)?;
            if wide_string(data, &mut at)? == sheet {
                id = Some(found);
            }
        }
    }
    let id = id?;
    let mut target = None;
    elements(&part(archive, "xl/_rels/workbook.bin.rels")?, |e, _| {
        if attr(e, b"Id").as_deref() == Some(&id) {
            target = attr(e, b"Target");
        }
    })?;
    let target = target?;
    let name = match target.strip_prefix('/') {
        Some(absolute) => absolute.to_owned(),
        None => format!("xl/{target}"),
    };

    let records = part(archive, &name)?;
    let mut hidden = Hidden::default();
    let (mut at, mut default_hidden) = (0, false);
    let mut shown = BTreeSet::new();
    while at < records.len() {
        let (kind, data) = biff12(&records, &mut at)?;
        match kind {
            // BrtWsFmtInfo
            485 => default_hidden = le16(data, 8)? & 0x2 != 0,
            // BrtColInfo
            60 => {
                let (first, last) = (le32(data, 0)?, le32(data, 4)?);
                if le16(data, 16)? & 0x1 != 0 || le32(data, 8)? == 0 {
                    insert(
                        &mut hidden.cols,
                        first,
                        last.saturating_add(1).saturating_sub(first),
                        &cols,
                    );
                }
            }
            // BrtRowHdr
            0 => {
                let row = le32(data, 0)?;
                if data.get(11)? & 0x10 != 0 || le16(data, 8)? == 0 {
                    insert(&mut hidden.rows, row, 1, &rows);
                } else {
                    shown.insert(row);
                }
            }
            _ => {}
        }
    }
    if default_hidden {
        hidden.rows.extend(rows.filter(|r| !shown.contains(r)));
    }
    Some(hidden)
}

fn part<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, name: &str) -> Option<Vec<u8>> {
    let file = archive.by_name(name).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_PART_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_PART_BYTES).then_some(bytes)
}

/// Every start tag, in order. `None` on malformed XML.
fn elements(xml: &[u8], mut each: impl FnMut(&BytesStart, bool)) -> Option<()> {
    let mut reader = Reader::from_reader(xml);
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => each(&e, false),
            Event::Empty(e) => each(&e, true),
            Event::Eof => return Some(()),
            _ => {}
        }
    }
}

fn attr(element: &BytesStart, name: &[u8]) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| std::str::from_utf8(&a.value).ok().map(str::to_owned))
        .and_then(|v| quick_xml::escape::unescape(&v).ok().map(|v| v.into_owned()))
}

fn flag(value: Option<String>) -> bool {
    matches!(value.as_deref(), Some("1" | "true"))
}

fn zero(value: Option<String>) -> bool {
    value.and_then(|v| v.parse::<f64>().ok()) == Some(0.0)
}

fn insert(set: &mut BTreeSet<u32>, from: u32, count: u32, within: &Range<u32>) {
    set.extend(from.max(within.start)..from.saturating_add(count).min(within.end));
}

fn xlsx<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    sheet: &str,
    rows: Range<u32>,
    cols: Range<u32>,
) -> Option<Hidden> {
    let mut id = None;
    elements(&part(archive, "xl/workbook.xml")?, |e, _| {
        if e.local_name().as_ref() == b"sheet" && attr(e, b"name").as_deref() == Some(sheet) {
            // `r:id`; `sheetId` has another local name.
            id = attr(e, b"id");
        }
    })?;
    let id = id?;
    let mut target = None;
    elements(&part(archive, "xl/_rels/workbook.xml.rels")?, |e, _| {
        if attr(e, b"Id").as_deref() == Some(&id) {
            target = attr(e, b"Target");
        }
    })?;
    let target = target?;
    let name = match target.strip_prefix('/') {
        Some(absolute) => absolute.to_owned(),
        None => format!("xl/{target}"),
    };

    let mut hidden = Hidden::default();
    let (mut next, mut default_hidden) = (0u32, false);
    let mut shown = BTreeSet::new();
    elements(&part(archive, &name)?, |e, _| {
        match e.local_name().as_ref() {
            b"sheetFormatPr" => default_hidden = flag(attr(e, b"zeroHeight")),
            b"col" => {
                let number = |key| attr(e, key).and_then(|v| v.parse::<u32>().ok());
                if (flag(attr(e, b"hidden")) || zero(attr(e, b"width")))
                    && let (Some(min), Some(max)) = (number(b"min"), number(b"max"))
                    && min >= 1
                {
                    insert(
                        &mut hidden.cols,
                        min - 1,
                        max.saturating_add(1).saturating_sub(min),
                        &cols,
                    );
                }
            }
            b"row" => {
                let row = attr(e, b"r")
                    .and_then(|v| v.parse::<u32>().ok())
                    .map_or(next, |r| r.saturating_sub(1));
                next = row.saturating_add(1);
                if flag(attr(e, b"hidden")) || zero(attr(e, b"ht")) {
                    insert(&mut hidden.rows, row, 1, &rows);
                } else {
                    shown.insert(row);
                }
            }
            _ => {}
        }
    })?;
    // Rows the part does not list take the sheet's default.
    if default_hidden {
        hidden.rows.extend(rows.filter(|r| !shown.contains(r)));
    }
    Some(hidden)
}

fn ods<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    sheet: &str,
    rows: Range<u32>,
    cols: Range<u32>,
) -> Option<Hidden> {
    let mut hidden = Hidden::default();
    let (mut inside, mut found) = (false, false);
    let (mut row, mut col) = (0u32, 0u32);
    elements(&part(archive, "content.xml")?, |e, _| {
        let repeated = |key| {
            attr(e, key)
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(1)
        };
        let concealed = || attr(e, b"visibility").is_some_and(|v| v != "visible");
        match e.local_name().as_ref() {
            b"table" => {
                inside = attr(e, b"name").as_deref() == Some(sheet);
                found |= inside;
                (row, col) = (0, 0);
            }
            b"table-column" if inside => {
                let count = repeated(b"number-columns-repeated");
                if concealed() {
                    insert(&mut hidden.cols, col, count, &cols);
                }
                col = col.saturating_add(count);
            }
            b"table-row" if inside => {
                let count = repeated(b"number-rows-repeated");
                if concealed() {
                    insert(&mut hidden.rows, row, count, &rows);
                }
                row = row.saturating_add(count);
            }
            _ => {}
        }
    })?;
    found.then_some(hidden)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn ods_reports_collapsed_rows_and_columns_across_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.ods");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file("content.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(
            br#"<office:document-content xmlns:office="o" xmlns:table="t"><table:table table:name="A&amp;B"><table:table-column/><table:table-column table:visibility="collapse" table:number-columns-repeated="2"/><table:table-row table:number-rows-repeated="3"/><table:table-row table:visibility="filter" table:number-rows-repeated="1000000"/></table:table></office:document-content>"#,
        )
        .unwrap();
        zip.finish().unwrap();
        let hidden = read(&path, "A&B", 0..5, 0..5).unwrap();
        assert_eq!(hidden.cols, BTreeSet::from([1, 2]));
        assert_eq!(hidden.rows, BTreeSet::from([3, 4]));
        assert_eq!(read(&path, "Missing", 0..5, 0..5), None);
    }

    #[test]
    fn xlsx_column_span_ending_at_u32_max_does_not_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.xlsx");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, xml) in [
            (
                "xl/workbook.xml",
                r#"<workbook><sheet name="S" r:id="rId1"/></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Target="sheet.xml"/></Relationships>"#,
            ),
            (
                "xl/sheet.xml",
                r#"<worksheet><col min="2" max="4294967295" hidden="1"/></worksheet>"#,
            ),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(xml.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let hidden = read(&path, "S", 0..3, 0..4).unwrap();
        assert_eq!(hidden.cols, BTreeSet::from([1, 2, 3]));
    }

    #[test]
    fn xls_reports_hidden_rows_and_columns_per_sheet() {
        // Written by xlwt: row 2 and column B of the first sheet hidden,
        // row 3 of the second.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/xlsx/fixtures/hidden.xls");
        let first = read(&path, "Données", 0..3, 0..3).unwrap();
        assert_eq!(first.rows, BTreeSet::from([1]));
        assert_eq!(first.cols, BTreeSet::from([1]));
        let other = read(&path, "Other", 0..3, 0..1).unwrap();
        assert_eq!(other.rows, BTreeSet::from([2]));
        assert!(other.cols.is_empty());
        assert_eq!(read(&path, "Missing", 0..3, 0..3), None);
        // The loaded sheet carries them to PDF export.
        let (_, sheet) = super::super::load_workbook_sheet(&path, 0).result.unwrap();
        assert_eq!(sheet.inventory.concealed, Some(first));
    }

    /// One BIFF12 record.
    fn record(kind: u16, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if kind < 0x80 {
            out.push(kind as u8);
        } else {
            out.extend([(kind & 0x7f) as u8 | 0x80, (kind >> 7) as u8]);
        }
        let mut length = data.len();
        loop {
            let byte = (length & 0x7f) as u8;
            length >>= 7;
            out.push(byte | if length > 0 { 0x80 } else { 0 });
            if length == 0 {
                break;
            }
        }
        out.extend_from_slice(data);
        out
    }

    fn wide(text: &str) -> Vec<u8> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut out = (units.len() as u32).to_le_bytes().to_vec();
        out.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        out
    }

    /// `BrtRowHdr`; `hidden` sets `fDyZero`.
    fn row(index: u32, hidden: bool) -> Vec<u8> {
        let mut data = index.to_le_bytes().to_vec();
        data.extend([0, 0, 0, 0, 0x2c, 0x01, 0, if hidden { 0x10 } else { 0 }]);
        // fPhShow and an empty span list, padded past one length byte.
        data.resize(140, 0);
        record(0, &data)
    }

    fn xlsb_fixture(path: &Path, sheet: &[Vec<u8>]) {
        let mut bundle = 0u32.to_le_bytes().to_vec();
        bundle.extend(1u32.to_le_bytes());
        bundle.extend(wide("rId1"));
        bundle.extend(wide("Données"));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let mut put = |name: &str, bytes: &[u8]| {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        };
        put("xl/workbook.bin", &record(156, &bundle));
        put(
            "xl/_rels/workbook.bin.rels",
            br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.bin"/></Relationships>"#,
        );
        put("xl/worksheets/sheet1.bin", &sheet.concat());
        zip.finish().unwrap();
    }

    #[test]
    fn xlsb_reports_hidden_rows_and_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.xlsb");
        // BrtColInfo: columns C..=D, fHidden.
        let mut column = [2u32, 3, 2304, 0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>();
        column.extend([1, 0]);
        xlsb_fixture(
            &path,
            &[
                record(60, &column),
                row(0, false),
                row(1, true),
                row(4, false),
            ],
        );
        let hidden = read(&path, "Données", 0..6, 0..6).unwrap();
        assert_eq!(hidden.rows, BTreeSet::from([1]));
        assert_eq!(hidden.cols, BTreeSet::from([2, 3]));
        assert_eq!(read(&path, "Missing", 0..6, 0..6), None);

        // BrtWsFmtInfo with fDyZero hides every row the sheet does not list.
        let format = record(485, &[0, 0, 0, 0, 8, 0, 0x2c, 0x01, 2, 0, 0, 0]);
        xlsb_fixture(&path, &[format, row(1, false)]);
        let hidden = read(&path, "Données", 0..3, 0..1).unwrap();
        assert_eq!(hidden.rows, BTreeSet::from([0, 2]));
    }
}
