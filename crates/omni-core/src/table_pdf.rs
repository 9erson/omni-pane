//! Spreadsheet values as a print document (#602): page orientation, fit to
//! width, column splitting and repeating header rows, printed through
//! [`crate::web_pdf`]. WebKit does not repeat `<thead>` when printing, so rows
//! are paged here: monospace text broken at any character makes row heights
//! predictable.

use crate::web_pdf::{PageSetup, printable_document};
use std::fmt::Write as _;

/// The most cells one PDF holds.
pub const MAX_CELLS: usize = 200_000;
/// Estimated width of one character and of a cell's padding, in CSS pixels.
const CHAR_PX: usize = 6;
const PAD_PX: usize = 10;
/// Longer cells wrap.
const MAX_CHARS: usize = 40;
const LINE_PX: usize = 13;
/// Padding and border above and below a row.
const ROW_PX: usize = 5;
/// A sheet's name above its table.
const TITLE_PX: usize = 25;

const CSS: &str = "body{font-size:10px}\
h2{font-size:13px;line-height:19px;height:19px;margin:0 0 6px;white-space:nowrap;overflow:hidden}\
section+section{break-before:page}\
table{table-layout:fixed;max-width:none;border-collapse:collapse}\
tr{break-inside:avoid}\
th,td{box-sizing:border-box;padding:2px 4px;border:1px solid #999;vertical-align:top;\
white-space:pre-wrap;word-break:break-all;font:9.8px/13px Menlo,monospace}\
th{background:#eee;font-weight:bold}";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Orientation {
    /// Landscape when a table is wider than a portrait page.
    #[default]
    Auto,
    Portrait,
    Landscape,
}

/// One worksheet's values.
#[derive(Clone, Debug, Default)]
pub struct Table {
    pub name: String,
    /// Repeats at the top of every page.
    pub header: Option<Vec<String>>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    fn column_widths(&self) -> Vec<usize> {
        let mut widths: Vec<usize> = Vec::new();
        for row in self.header.iter().chain(&self.rows) {
            widths.resize(widths.len().max(row.len()), 0);
            for (width, cell) in widths.iter_mut().zip(row) {
                let longest = max_line_units(cell);
                *width = (*width).max(longest.min(MAX_CHARS));
            }
        }
        widths
            .into_iter()
            .map(|chars| chars.max(2) * CHAR_PX + PAD_PX)
            .collect()
    }
}

/// Monospace columns a line takes; East Asian and emoji characters take two.
fn units(line: &str) -> usize {
    if line.is_ascii() {
        return line.len();
    }
    line.chars()
        .map(|c| if c >= '\u{2e80}' { 2 } else { 1 })
        .sum()
}

/// Longest line width in monospace columns, with a single-pass fast path for
/// printable ASCII single-line cells.
#[inline]
fn max_line_units(cell: &str) -> usize {
    let bytes = cell.as_bytes();
    if bytes.iter().all(|&b| (0x20..0x80).contains(&b)) {
        return bytes.len();
    }
    if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
        cell.lines().map(units).max().unwrap_or(0)
    } else {
        units(cell)
    }
}

#[inline]
fn cell_lines(cell: &str, room: usize) -> usize {
    let bytes = cell.as_bytes();
    if bytes.len() <= room && bytes.iter().all(|&b| b != b'\n' && b < 0x80) {
        return 1;
    }
    cell.split('\n')
        .map(|line| units(line).div_ceil(room).max(1))
        .sum()
}

/// The printed height of one row.
fn row_height(cells: &[String], rooms: &[usize], columns: std::ops::Range<usize>) -> usize {
    let lines = columns
        .map(|i| cells.get(i).map_or(1, |cell| cell_lines(cell, rooms[i])))
        .max()
        .unwrap_or(1);
    lines * LINE_PX + ROW_PX
}

/// Rows grouped into pages of `room` pixels; a taller row stands alone.
fn paginate(heights: &[usize], room: usize) -> Vec<std::ops::Range<usize>> {
    split(heights, room)
}

/// Column ranges that each fit in `room` pixels; a wider column stands alone.
fn split(widths: &[usize], room: usize) -> Vec<std::ops::Range<usize>> {
    let mut groups = Vec::new();
    let (mut start, mut used) = (0, 0);
    for (i, &width) in widths.iter().enumerate() {
        if i > start && used + width > room {
            groups.push(start..i);
            (start, used) = (i, 0);
        }
        used += width;
    }
    groups.push(start..widths.len());
    groups
}

#[inline]
fn write_escaped(out: &mut Vec<u8>, bytes: &[u8]) {
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: &[u8] = match b {
            b'&' => b"&amp;",
            b'<' => b"&lt;",
            b'>' => b"&gt;",
            _ => continue,
        };
        if start < i {
            out.extend_from_slice(&bytes[start..i]);
        }
        out.extend_from_slice(esc);
        start = i + 1;
    }
    if start < bytes.len() {
        out.extend_from_slice(&bytes[start..]);
    }
}

#[inline]
fn row(
    out: &mut Vec<u8>,
    cells: &[String],
    columns: std::ops::Range<usize>,
    open: &[u8],
    close: &[u8],
) {
    out.extend_from_slice(b"<tr>");
    let end = columns.end;
    let present_end = end.min(cells.len());
    if columns.start < present_end {
        for cell in &cells[columns.start..present_end] {
            out.extend_from_slice(open);
            write_escaped(out, cell.as_bytes());
            out.extend_from_slice(close);
        }
    }
    for _ in present_end.max(columns.start)..end {
        out.extend_from_slice(open);
        out.extend_from_slice(close);
    }
    out.extend_from_slice(b"</tr>");
}

/// The print document and the page it is set up for. With `fit`, every
/// column shares the page width; without, wide tables continue on further
/// pages.
pub fn document(
    title: &str,
    tables: &[Table],
    orientation: Orientation,
    fit: bool,
) -> Result<(String, PageSetup), String> {
    let cells: usize = tables.iter().flat_map(|t| &t.rows).map(Vec::len).sum();
    if cells > MAX_CELLS {
        return Err(format!("More than {MAX_CELLS} cells; export a selection"));
    }
    let widths: Vec<Vec<usize>> = tables.iter().map(Table::column_widths).collect();
    let widest = widths.iter().map(|w| w.iter().sum()).max().unwrap_or(0);
    let mut setup = PageSetup::default();
    setup.landscape = match orientation {
        Orientation::Auto => widest as f64 > setup.printable_width(),
        Orientation::Portrait => false,
        Orientation::Landscape => true,
    };
    let room = setup.printable_width();
    if fit && widest as f64 > room {
        // A border pixel per column, so nothing lands past the edge.
        let columns = widths.iter().map(Vec::len).max().unwrap_or(0);
        setup.viewport = u32::try_from(widest + columns + 2).ok();
    }
    // A wide viewport shrinks onto the sheet, so a page holds more of it.
    let shrink = setup
        .viewport
        .map_or(1.0, |v| setup.printable_width() / f64::from(v));
    // A little short of the sheet, so WebKit never breaks a page of its own.
    let height = (setup.page_size().1 - 2.0 * setup.margin) / shrink * 0.95;
    let text_bytes: usize = tables
        .iter()
        .flat_map(|t| t.header.iter().chain(&t.rows))
        .flat_map(|r| r.iter())
        .map(String::len)
        .sum();
    let mut body: Vec<u8> = Vec::with_capacity(text_bytes + cells * 10 + 256);
    for (table, widths) in tables.iter().zip(&widths) {
        let rooms: Vec<usize> = widths
            .iter()
            .map(|&w| ((w - PAD_PX) / CHAR_PX).max(1))
            .collect();
        let escaped_name =
            (tables.len() > 1).then(|| table.name.replace('&', "&amp;").replace('<', "&lt;"));
        let groups = if fit {
            std::iter::once(0..widths.len()).collect()
        } else {
            split(widths, (room as usize).saturating_sub(8))
        };
        for columns in groups {
            let mut room = height as usize;
            if tables.len() > 1 {
                room = room.saturating_sub(TITLE_PX);
            }
            if let Some(header) = &table.header {
                room = room.saturating_sub(row_height(header, &rooms, columns.clone()));
            }
            let heights: Vec<usize> = table
                .rows
                .iter()
                .map(|cells| row_height(cells, &rooms, columns.clone()))
                .collect();
            let total: usize = widths[columns.clone()].iter().sum();
            let mut table_head = String::with_capacity(columns.len() * 28 + 64);
            let _ = write!(table_head, "<table style=\"width:{total}px\"><colgroup>");
            for width in &widths[columns.clone()] {
                let _ = write!(table_head, "<col style=\"width:{width}px\">");
            }
            table_head.push_str("</colgroup>");
            let mut table_head_bytes = table_head.into_bytes();
            if let Some(header) = &table.header {
                table_head_bytes.extend_from_slice(b"<thead>");
                row(
                    &mut table_head_bytes,
                    header,
                    columns.clone(),
                    b"<th>",
                    b"</th>",
                );
                table_head_bytes.extend_from_slice(b"</thead>");
            }
            table_head_bytes.extend_from_slice(b"<tbody>");
            for page in paginate(&heights, room) {
                body.extend_from_slice(b"<section>");
                if let Some(name) = &escaped_name {
                    body.extend_from_slice(b"<h2>");
                    body.extend_from_slice(name.as_bytes());
                    body.extend_from_slice(b"</h2>");
                }
                body.extend_from_slice(&table_head_bytes);
                for cells in &table.rows[page] {
                    row(&mut body, cells, columns.clone(), b"<td>", b"</td>");
                }
                body.extend_from_slice(b"</tbody></table></section>");
            }
        }
    }
    let body = String::from_utf8(body).expect("generated table HTML is valid UTF-8");
    Ok((printable_document(title, &body, CSS), setup))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(columns: usize, text: &str) -> Table {
        Table {
            name: "S".into(),
            header: Some((0..columns).map(|i| format!("h{i}")).collect()),
            rows: vec![vec![text.to_owned(); columns]],
        }
    }

    #[test]
    fn wide_tables_turn_landscape_and_fit_or_split() {
        let narrow = [table(2, "a<b")];
        let (html, setup) = document("t", &narrow, Orientation::Auto, true).unwrap();
        assert!(!setup.landscape && setup.viewport.is_none());
        assert!(html.contains("<thead><tr><th>h0</th>"));
        assert!(html.contains("<td>a&lt;b</td>"));

        // 20 columns of 10 characters are 1400 px.
        let wide = [table(20, "0123456789")];
        let (html, setup) = document("t", &wide, Orientation::Auto, true).unwrap();
        assert!(setup.landscape);
        assert_eq!(setup.viewport, Some(1422));
        assert_eq!(html.matches("<thead>").count(), 1);

        let (html, setup) = document("t", &wide, Orientation::Portrait, false).unwrap();
        assert!(!setup.landscape && setup.viewport.is_none());
        // Seven 70 px columns fit 532 px, so twenty take three tables.
        assert_eq!(html.matches("<thead>").count(), 3);
        assert!(html.contains("h19"));
    }

    #[test]
    fn every_page_of_rows_carries_the_header() {
        let long = Table {
            rows: vec![vec!["x".into()]; 100],
            ..table(1, "x")
        };
        let (html, _) = document("t", &[long], Orientation::Auto, true).unwrap();
        // 720 pt of portrait Letter hold 37 rows of 18 px under the header.
        assert_eq!(html.matches("<thead>").count(), 3);
        assert_eq!(html.matches("<td>").count(), 100);
    }

    #[test]
    fn sheets_start_their_own_page_and_huge_tables_are_refused() {
        let two = [table(1, "x"), table(1, "y")];
        let (html, _) = document("t", &two, Orientation::Auto, true).unwrap();
        assert_eq!(html.matches("<section><h2>S</h2>").count(), 2);
        let huge = Table {
            rows: vec![vec![String::new(); 1000]; 201],
            ..Table::default()
        };
        assert!(document("t", &[huge], Orientation::Auto, true).is_err());
    }
}
