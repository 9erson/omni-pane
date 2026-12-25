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
    let mut archive = zip::ZipArchive::new(BufReader::new(file)).ok()?;
    match extension.to_str()? {
        "xlsx" | "xlsm" => xlsx(&mut archive, sheet, rows, cols),
        "ods" => ods(&mut archive, sheet, rows, cols),
        _ => None,
    }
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
                        (max + 1).saturating_sub(min),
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
}
