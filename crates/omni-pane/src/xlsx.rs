use super::{Command, name};
use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::announce;
use crate::text_input::SetText as _;
use gpui::Role;
use omni_core::sheet_convert::{Encoding, SourceEncoding};
mod hidden;
mod print;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::table_pdf::Orientation;

use crate::file_watch::Stamp;
use crate::save_flow::{SaveFailure, SavePlan};
use calamine::{Data, Reader, open_workbook_auto};
use chrono::{Datelike, Timelike};
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, FocusHandle, Focusable,
    ListHorizontalSizingBehavior, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Render, ScrollStrategy, UniformListDecoration, UniformListScrollHandle, WeakEntity, Window,
    div, point, prelude::*, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Sizable,
    menu::{ContextMenuExt, PopupMenu},
};
use omni_core::sheet_edit::SheetEdits;
use omni_core::{MediaState, Resource, viewer::spreadsheet_format_from_extension};
use std::{
    collections::BTreeMap,
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

const ROW_HEIGHT: f64 = 22.0;
const COL_WIDTH: f64 = 72.0;
const GUTTER_WIDTH: f64 = 48.0;
const STRIP_HEIGHT: f64 = 26.0;
const HEADER_HEIGHT: f64 = 20.0;
/// Used-range cells materialized per sheet; larger sheets stay closed behind the
/// error card instead of windowing the parse.
const MAX_SHEET_CELLS: u64 = 2_000_000;
/// Extra columns rendered past the visible window so one-frame scroll lag never
/// exposes blank columns.
const COL_WINDOW_MARGIN: usize = 2;
const MAX_SHEET_TABS_SHOWN: usize = 5;

/// Absolute sheet cell coordinates, `(row, col)`, zero-based.
type CellRef = (u32, u32);

/// Type of the cached value. Dates export as displayed text so the target
/// workbook does not silently reinterpret a serial under another epoch.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CellKind {
    Blank,
    /// Loaded numeric value (`Data::Int`/`Data::Float`).
    Number(f64),
    /// Loaded string: saved verbatim, never re-parsed ("00123" survives).
    Text,
    Bool(bool),
    DateTime,
    Duration,
    /// Loaded error cell: saved as its rendered text.
    Error,
}

/// A materialized display cell: pre-rendered text plus numeric alignment.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SheetCell {
    pub text: String,
    pub numeric: bool,
    kind: CellKind,
}

impl SheetCell {
    /// The loaded value with its type, for writing another workbook.
    fn typed(&self) -> omni_core::ods_write::Cell {
        use omni_core::ods_write::Cell;
        match self.kind {
            CellKind::Number(n) => Cell::Number(n),
            CellKind::Bool(b) => Cell::Bool(b),
            _ => Cell::Text(self.text.clone()),
        }
    }

    /// Its number or boolean for JSON; `None` for what stays text.
    fn json(&self) -> Option<serde_json::Value> {
        const EXACT: f64 = 9_007_199_254_740_992.0;
        match self.kind {
            CellKind::Number(n) if n.fract() == 0.0 && n.abs() < EXACT => Some((n as i64).into()),
            CellKind::Number(n) => serde_json::Number::from_f64(n).map(Into::into),
            CellKind::Bool(b) => Some(b.into()),
            _ => None,
        }
    }

    fn blank() -> Self {
        Self {
            text: String::new(),
            numeric: false,
            kind: CellKind::Blank,
        }
    }
}

/// The parsed container a workbook was read from. Saves refuse any container
/// that a rust_xlsxwriter rewrite would mislabel or mangle.
#[derive(Clone, Copy, Debug, PartialEq)]
enum WorkbookContainer {
    Xlsx,
    Xls,
    Xlsb,
    Ods,
    Delimited,
}

#[derive(Clone, Debug)]
struct Delimited {
    source: Arc<str>,
    delimiter: char,
    layout: Arc<omni_core::csv::CsvLayout>,
    /// Maps the live grid back to source records through row and column
    /// inserts and deletes (#529).
    shape: omni_core::csv::CsvShape,
    ragged: usize,
    /// The file's own bytes, and how they spell `source`.
    raw: Arc<[u8]>,
    encoding: SourceEncoding,
}

/// How to read a delimited file, where the user overrode the guess.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Reading {
    delimiter: Option<char>,
    encoding: Option<Encoding>,
}

#[derive(Clone, Debug, Default)]
struct Inventory {
    formulas: BTreeMap<CellRef, String>,
    hidden: Vec<String>,
    /// Hidden rows and columns; `None` when the format cannot say.
    concealed: Option<hidden::Hidden>,
    names: Vec<String>,
    merges: Option<Vec<calamine::Dimensions>>,
    macros: String,
    links: Option<usize>,
}

fn address((row, col): CellRef) -> String {
    format!("{}{}", column_label(col), row + 1)
}

/// Parsed workbook state for the active sheet, held per open tab until the next
/// parse replaces it. Cloned (then modified) by structural row/column
/// operations (#529); the `Arc<LoadedSheet>` snapshots stay immutable.
#[derive(Clone, Debug)]
pub(crate) struct LoadedSheet {
    pub sheet_names: Vec<String>,
    /// Absolute `(row, col)` of the used range's first cell so the grid keeps
    /// real spreadsheet addressing (data starting at B5 shows row 5, column B).
    pub start: CellRef,
    pub rows: u32,
    pub cols: u32,
    /// Row-major used-range grid; blank cells carry empty text.
    pub grid: Vec<Vec<SheetCell>>,
    pub used_cells: u64,
    /// Container the workbook was parsed from, recorded so saves can refuse
    /// rewrites they cannot perform losslessly.
    container: WorkbookContainer,
    /// The active sheet has formulas, or the formula scan failed.
    pub has_formulas: bool,
    inventory: Inventory,
    delimited: Option<Delimited>,
    /// True when loaded via the fast head-row streaming preview while the full
    /// workbook hydrates in the background. Edits/saves are blocked until full.
    pub preview: bool,
}

/// The column width that shows `chars` characters, padding included.
fn text_width(chars: usize) -> f64 {
    chars as f64 * 7.2 + 14.0
}

impl LoadedSheet {
    /// Starting widths. A clipped date reads as another date, so columns
    /// holding dates start wide enough for them.
    fn column_widths(&self) -> omni_core::sheet_edit::ColumnWidths {
        const SAMPLE: usize = 1000;
        let cols = self.cols as usize;
        let mut widths = omni_core::sheet_edit::ColumnWidths::new(cols, COL_WIDTH);
        for c in 0..cols {
            let longest = (self.grid.iter().take(SAMPLE))
                .filter_map(|row| row.get(c))
                .filter(|cell| match cell.kind {
                    CellKind::DateTime | CellKind::Duration => true,
                    CellKind::Text => omni_core::sheet_edit::is_iso_date(&cell.text),
                    _ => false,
                })
                .map(|cell| cell.text.chars().count())
                .max();
            if let Some(width) = longest.map(text_width).filter(|w| *w > COL_WIDTH) {
                widths.resize(c, width);
            }
        }
        widths
    }

    fn value<'a>(&'a self, edits: &'a SheetEdits, index: u32, r: usize, c: usize) -> &'a str {
        edits.cell_value(index as usize, r, c, &self.grid[r][c].text)
    }

    fn formula(&self, r: usize, c: usize) -> Option<&str> {
        self.inventory
            .formulas
            .get(&(self.start.0 + r as u32, self.start.1 + c as u32))
            .map(String::as_str)
    }

    /// The sheet after a structural op (#529): cells, formula addresses and
    /// the delimited source mapping all shift together.
    fn restructured(&self, op: omni_core::sheet_edit::StructureOp) -> Self {
        use omni_core::sheet_edit::{CellCoord, StructureOp as Op};
        let mut sheet = self.clone();
        let blank = SheetCell::blank;
        let grid = &mut sheet.grid;
        match op {
            Op::InsertRows { at, count } => {
                let cols = sheet.cols as usize;
                let at = at.min(grid.len());
                grid.splice(at..at, (0..count).map(|_| vec![blank(); cols]));
            }
            Op::DeleteRows { at, count } => {
                grid.drain(at.min(grid.len())..(at + count).min(grid.len()));
            }
            Op::InsertCols { at, count } => {
                for row in grid.iter_mut() {
                    let at = at.min(row.len());
                    row.splice(at..at, (0..count).map(|_| blank()));
                }
                sheet.cols += count as u32;
            }
            Op::DeleteCols { at, count } => {
                for row in grid.iter_mut() {
                    row.drain(at.min(row.len())..(at + count).min(row.len()));
                }
                sheet.cols = sheet.cols.saturating_sub(count as u32);
            }
        }
        sheet.rows = sheet.grid.len() as u32;
        sheet.used_cells = sheet
            .grid
            .iter()
            .flatten()
            .filter(|cell| !cell.text.is_empty())
            .count() as u64;
        let (r0, c0) = sheet.start;
        sheet.inventory.formulas = std::mem::take(&mut sheet.inventory.formulas)
            .into_iter()
            .filter_map(|((r, c), formula)| {
                let to = op.map(CellCoord {
                    row: (r - r0) as usize,
                    col: (c - c0) as usize,
                })?;
                Some(((r0 + to.row as u32, c0 + to.col as u32), formula))
            })
            .collect();
        if let Some(concealed) = &mut sheet.inventory.concealed {
            let rows = matches!(op, Op::InsertRows { .. } | Op::DeleteRows { .. });
            let shift = |set: &mut std::collections::BTreeSet<u32>, start: u32, row: bool| {
                *set = std::mem::take(set)
                    .into_iter()
                    .filter_map(|i| {
                        let at = (i - start) as usize;
                        let to = op.map(if row {
                            CellCoord { row: at, col: 0 }
                        } else {
                            CellCoord { row: 0, col: at }
                        })?;
                        Some(start + if row { to.row } else { to.col } as u32)
                    })
                    .collect();
            };
            if rows {
                shift(&mut concealed.rows, r0, true);
            } else {
                shift(&mut concealed.cols, c0, false);
            }
        }
        if let Some(data) = &mut sheet.delimited {
            data.shape.apply(op);
        }
        sheet
    }

    fn refusal(&self, path: &Path) -> Option<String> {
        save_refusal(
            self.sheet_names.len(),
            path,
            self.container,
            self.has_formulas,
        )
        .or_else(|| {
            self.delimited
                .as_ref()
                .filter(|d| d.layout.malformed > 0)
                .map(|_| "Malformed quoting — use Export Copy".to_string())
        })
    }

    pub fn is_empty(&self) -> bool {
        self.rows == 0 || self.cols == 0
    }

    #[cfg(test)]
    pub fn cell(&self, at: CellRef) -> &SheetCell {
        let rel = (
            at.0.saturating_sub(self.start.0),
            at.1.saturating_sub(self.start.1),
        );
        self.grid
            .get(rel.0 as usize)
            .and_then(|row| row.get(rel.1 as usize))
            .unwrap_or_else(|| Self::blank_static())
    }

    #[cfg(test)]
    fn blank_static() -> &'static SheetCell {
        static BLANK: std::sync::OnceLock<SheetCell> = std::sync::OnceLock::new();
        BLANK.get_or_init(SheetCell::blank)
    }
}

#[derive(Clone, Debug)]
enum LoadError {
    TooLarge { cells: u64 },
    Failed(String),
}

impl LoadError {
    fn reason(&self) -> String {
        match self {
            Self::TooLarge { cells } => format!("Sheet too large to display ({cells} cells)"),
            Self::Failed(reason) => reason.clone(),
        }
    }
}

struct LoadOutcome {
    stamp: Stamp,
    result: Result<(u32, Arc<LoadedSheet>), LoadError>,
    file_size: u64,
}

use crate::viewer::px_f64;

/// Rendered spreadsheet column letters for a zero-based index: A..Z, AA..ZZ, ...
fn column_label(mut index: u32) -> String {
    let mut buf = Vec::new();
    index += 1;
    while index > 0 {
        buf.push(b'A' + ((index - 1) % 26) as u8);
        index = (index - 1) / 26;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_default()
}

/// Stack-buffer decimal formatting for `i64` values, bypassing `core::fmt`
/// machinery on hot spreadsheet loads with hundreds of thousands of numbers.
fn format_i64(value: i64) -> String {
    let mut buf = [0u8; 20];
    let mut pos = buf.len();
    let neg = value < 0;
    let mut n = value.unsigned_abs();
    if n == 0 {
        return "0".to_owned();
    }
    while n > 0 {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }
    // SAFETY: `buf[pos..]` contains only ASCII digits and an optional `-`.
    unsafe { std::str::from_utf8_unchecked(&buf[pos..]) }.to_owned()
}

/// Use the shortest decimal representation that round-trips.
fn trim_number(value: f64) -> String {
    if !value.is_finite() {
        return "#NUM!".to_owned();
    }
    if value == value.trunc() && value.abs() < 1e15 {
        return format_i64(value as i64);
    }
    value.to_string()
}

/// `1900-01-01`-style display; the time part appears only when present.
fn format_datetime_parts(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> String {
    let date = format!("{year:04}-{month:02}-{day:02}");
    if hour == 0 && min == 0 && sec == 0 {
        date
    } else {
        format!("{date} {hour:02}:{min:02}:{sec:02}")
    }
}

/// Excel `[h]:mm:ss` durations; hours may exceed 24.
fn format_duration(value: f64) -> String {
    let total = (value * 86_400.0).round() as i64;
    let (hours, rem) = (total / 3600, total % 3600);
    format!("{}:{:02}:{:02}", hours, rem / 60, rem % 60)
}

/// Every sheet of a workbook as typed values (#645 merge).
pub(crate) fn workbook_cells(path: &Path) -> Result<Vec<omni_core::ods_write::Sheet>, String> {
    let mut sheets = Vec::new();
    let mut index = 0;
    loop {
        let (_, sheet) = load_workbook_sheet(path, index)
            .result
            .map_err(|e| e.reason())?;
        let count = sheet.sheet_names.len() as u32;
        sheets.push(omni_core::ods_write::Sheet {
            name: sheet.sheet_names[index as usize].clone(),
            rows: sheet
                .grid
                .iter()
                .map(|row| row.iter().map(SheetCell::typed).collect())
                .collect(),
        });
        index += 1;
        if index >= count {
            return Ok(sheets);
        }
    }
}

/// Cached cell values as calamine returns them (formula results, never
/// recalculated). Numbers render right-aligned; `None` for blank cells. The
/// loaded `Data` variant is kept in `kind` for type-faithful saves.
fn format_value(value: &Data) -> Option<SheetCell> {
    let (text, numeric, kind) = match value {
        Data::Empty => return None,
        Data::Int(i) => (format_i64(*i), true, CellKind::Number(*i as f64)),
        Data::Float(f) => (trim_number(*f), true, CellKind::Number(*f)),
        Data::String(s) => (s.clone(), false, CellKind::Text),
        Data::Bool(b) => (
            if *b { "TRUE" } else { "FALSE" }.to_owned(),
            false,
            CellKind::Bool(*b),
        ),
        Data::DateTime(dt) if dt.is_duration() => {
            (format_duration(dt.as_f64()), true, CellKind::Duration)
        }
        Data::DateTime(dt) => match dt.as_datetime() {
            Some(ndt) => (
                format_datetime_parts(
                    ndt.year(),
                    ndt.month(),
                    ndt.day(),
                    ndt.hour(),
                    ndt.minute(),
                    ndt.second(),
                ),
                false,
                CellKind::DateTime,
            ),
            None => ("#NUM!".to_owned(), false, CellKind::Error),
        },
        Data::DateTimeIso(s) | Data::DurationIso(s) => (s.clone(), false, CellKind::Text),
        Data::Error(e) => (e.to_string(), false, CellKind::Error),
    };
    Some(SheetCell {
        text,
        numeric,
        kind,
    })
}

/// Rows decoded by the fast streaming `.xlsx` preview before the full
/// workbook hydrates in the background.
pub(crate) const PREVIEW_ROWS: u32 = 200;

/// Parse an Excel column+row cell reference like `"B5"` into 0-based `(row, col)`.
fn parse_cell_ref(r: &[u8]) -> Option<(u32, u32)> {
    let mut col = 0u32;
    let mut row = 0u32;
    let mut in_row = false;
    for &b in r {
        if !in_row && b.is_ascii_alphabetic() {
            col = col
                .checked_mul(26)?
                .checked_add(u32::from(b.to_ascii_uppercase() - b'A') + 1)?;
        } else if b.is_ascii_digit() {
            in_row = true;
            row = row.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
        } else {
            return None;
        }
    }
    if col == 0 || row == 0 {
        return None;
    }
    Some((row - 1, col - 1))
}

/// Read the first [`PREVIEW_ROWS`] rows of an `.xlsx`/`.xlsm` sheet directly
/// via `quick_xml` without loading the entire worksheet XML or invoking
/// calamine. Falls back to `None` for non-OOXML formats or unreadable parts.
pub(crate) fn load_workbook_preview(path: &Path, requested_sheet: u32) -> Option<LoadOutcome> {
    use quick_xml::events::Event;
    use quick_xml::reader::Reader;
    use std::io::Read as _;

    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "xlsx" | "xlsm") {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let file_size = meta.len();
    let stamp = Stamp::read(path);
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file)).ok()?;

    // 1. Sheet names + relationship IDs from xl/workbook.xml.
    let mut wb_xml = Vec::new();
    archive
        .by_name("xl/workbook.xml")
        .ok()?
        .read_to_end(&mut wb_xml)
        .ok()?;
    let mut sheets: Vec<(String, String)> = Vec::new();
    {
        let mut reader = Reader::from_reader(&wb_xml[..]);
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                    if e.local_name().as_ref() == b"sheet" =>
                {
                    let mut name = String::new();
                    let mut rid = String::new();
                    for attr in e.attributes().flatten() {
                        match attr.key.local_name().as_ref() {
                            b"name" => {
                                name = attr
                                    .decode_and_unescape_value(reader.decoder())
                                    .ok()?
                                    .into_owned();
                            }
                            b"id" => {
                                rid = attr
                                    .decode_and_unescape_value(reader.decoder())
                                    .ok()?
                                    .into_owned();
                            }
                            _ => {}
                        }
                    }
                    if !name.is_empty() {
                        sheets.push((name, rid));
                    }
                }
                Ok(Event::Eof) => break,
                Err(_) => return None,
                _ => {}
            }
            buf.clear();
        }
    }
    if sheets.is_empty() {
        return None;
    }
    let active_sheet = requested_sheet.min((sheets.len() - 1) as u32);
    let target_rid = &sheets[active_sheet as usize].1;
    let sheet_names: Vec<String> = sheets.iter().map(|(n, _)| n.clone()).collect();

    // 2. Resolve target worksheet XML path from xl/_rels/workbook.xml.rels.
    let mut sheet_path = format!("xl/worksheets/sheet{}.xml", active_sheet + 1);
    if let Ok(mut rels_file) = archive.by_name("xl/_rels/workbook.xml.rels") {
        let mut rels_xml = Vec::new();
        if rels_file.read_to_end(&mut rels_xml).is_ok() {
            let mut reader = Reader::from_reader(&rels_xml[..]);
            let mut buf = Vec::new();
            loop {
                match reader.read_event_into(&mut buf) {
                    Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e))
                        if e.local_name().as_ref() == b"Relationship" =>
                    {
                        let mut id = String::new();
                        let mut target = String::new();
                        for attr in e.attributes().flatten() {
                            match attr.key.local_name().as_ref() {
                                b"Id" => {
                                    id = attr
                                        .decode_and_unescape_value(reader.decoder())
                                        .ok()?
                                        .into_owned();
                                }
                                b"Target" => {
                                    target = attr
                                        .decode_and_unescape_value(reader.decoder())
                                        .ok()?
                                        .into_owned();
                                }
                                _ => {}
                            }
                        }
                        if &id == target_rid && !target.is_empty() {
                            let clean = target.trim_start_matches('/');
                            sheet_path = if clean.starts_with("xl/") {
                                clean.to_owned()
                            } else {
                                format!("xl/{clean}")
                            };
                            break;
                        }
                    }
                    Ok(Event::Eof) | Err(_) => break,
                    _ => {}
                }
                buf.clear();
            }
        }
    }

    // 3. Lazily stream the first PREVIEW_ROWS rows from the target worksheet.
    let mut raw_cells: Vec<(u32, u32, String, u8)> = Vec::new();
    let mut max_row = 0u32;
    let mut max_col = 0u32;
    let mut needs_shared_strings = false;
    {
        let entry = archive.by_name(&sheet_path).ok()?;
        let mut reader = Reader::from_reader(std::io::BufReader::new(entry));
        let mut buf = Vec::new();
        let mut cur_row: Option<u32> = None;
        let mut cur_col: u32 = 0;
        let mut cur_type: u8 = 0; // 0=num, 1=shared string, 2=bool, 3=inline/str, 4=err
        let mut in_v = false;
        let mut in_t = false;
        let mut cur_val = String::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                    b"row" => {
                        let mut r_num = None;
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"r" {
                                r_num = std::str::from_utf8(&attr.value)
                                    .ok()
                                    .and_then(|s| s.parse::<u32>().ok())
                                    .and_then(|n| n.checked_sub(1));
                            }
                        }
                        let r = r_num.unwrap_or(max_row);
                        if r >= PREVIEW_ROWS {
                            break;
                        }
                        cur_row = Some(r);
                    }
                    b"c" => {
                        cur_type = 0;
                        cur_val.clear();
                        let mut cell_ref = None;
                        for attr in e.attributes().flatten() {
                            match attr.key.local_name().as_ref() {
                                b"r" => cell_ref = parse_cell_ref(&attr.value),
                                b"t" => {
                                    cur_type = match attr.value.as_ref() {
                                        b"s" => {
                                            needs_shared_strings = true;
                                            1
                                        }
                                        b"b" => 2,
                                        b"str" | b"inlineStr" => 3,
                                        b"e" => 4,
                                        _ => 0,
                                    };
                                }
                                _ => {}
                            }
                        }
                        if let Some((r, c)) = cell_ref {
                            if r >= PREVIEW_ROWS {
                                break;
                            }
                            cur_row = Some(r);
                            cur_col = c;
                        }
                    }
                    b"v" => {
                        in_v = true;
                        cur_val.clear();
                    }
                    b"t" => {
                        in_t = true;
                        cur_val.clear();
                    }
                    _ => {}
                },
                Ok(Event::Text(ref e)) if in_v || in_t => {
                    if let Ok(text) = e.unescape() {
                        cur_val.push_str(&text);
                    }
                }
                Ok(Event::End(ref e)) => match e.local_name().as_ref() {
                    b"v" => in_v = false,
                    b"t" => in_t = false,
                    b"c" => {
                        if let Some(r) = cur_row
                            && !cur_val.is_empty()
                        {
                            max_row = max_row.max(r + 1);
                            max_col = max_col.max(cur_col + 1);
                            raw_cells.push((r, cur_col, std::mem::take(&mut cur_val), cur_type));
                        }
                        cur_col += 1;
                    }
                    b"row" => {
                        cur_row = None;
                    }
                    _ => {}
                },
                Ok(Event::Eof) => break,
                Err(_) => return None,
                _ => {}
            }
            buf.clear();
        }
    }

    // 4. Read shared strings only when the preview rows actually referenced them.
    let mut shared: Vec<String> = Vec::new();
    if needs_shared_strings && let Ok(ss_entry) = archive.by_name("xl/sharedStrings.xml") {
        let mut reader = Reader::from_reader(std::io::BufReader::new(ss_entry));
        let mut buf = Vec::new();
        let mut in_si = false;
        let mut in_t = false;
        let mut cur = String::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(ref e)) => match e.local_name().as_ref() {
                    b"si" => {
                        in_si = true;
                        cur.clear();
                    }
                    b"t" if in_si => in_t = true,
                    _ => {}
                },
                Ok(Event::Text(ref e)) if in_t => {
                    if let Ok(text) = e.unescape() {
                        cur.push_str(&text);
                    }
                }
                Ok(Event::End(ref e)) => match e.local_name().as_ref() {
                    b"t" => in_t = false,
                    b"si" => {
                        in_si = false;
                        shared.push(std::mem::take(&mut cur));
                    }
                    _ => {}
                },
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }

    let rows = max_row.max(1).min(PREVIEW_ROWS);
    let cols = max_col.max(1);
    let mut grid = vec![vec![SheetCell::blank(); cols as usize]; rows as usize];
    let mut used_cells = 0u64;
    for (r, c, val, kind_tag) in raw_cells {
        if r >= rows || c >= cols {
            continue;
        }
        let cell = match kind_tag {
            1 => {
                let text = val
                    .parse::<usize>()
                    .ok()
                    .and_then(|idx| shared.get(idx))
                    .cloned()
                    .unwrap_or(val);
                SheetCell {
                    text,
                    numeric: false,
                    kind: CellKind::Text,
                }
            }
            2 => {
                let b = val == "1" || val.eq_ignore_ascii_case("true");
                SheetCell {
                    text: if b { "TRUE" } else { "FALSE" }.to_owned(),
                    numeric: false,
                    kind: CellKind::Bool(b),
                }
            }
            3 => SheetCell {
                text: val,
                numeric: false,
                kind: CellKind::Text,
            },
            4 => SheetCell {
                text: val,
                numeric: false,
                kind: CellKind::Error,
            },
            _ => {
                if let Ok(f) = val.parse::<f64>() {
                    SheetCell {
                        text: trim_number(f),
                        numeric: true,
                        kind: CellKind::Number(f),
                    }
                } else {
                    SheetCell {
                        text: val,
                        numeric: false,
                        kind: CellKind::Text,
                    }
                }
            }
        };
        if !cell.text.is_empty() {
            used_cells += 1;
        }
        grid[r as usize][c as usize] = cell;
    }

    Some(LoadOutcome {
        stamp,
        file_size,
        result: Ok((
            active_sheet,
            Arc::new(LoadedSheet {
                sheet_names,
                start: (0, 0),
                rows,
                cols,
                grid,
                used_cells,
                container: WorkbookContainer::Xlsx,
                has_formulas: false,
                inventory: Inventory::default(),
                delimited: None,
                preview: true,
            }),
        )),
    })
}

fn load_workbook_sheet(path: &Path, requested_sheet: u32) -> LoadOutcome {
    load_as(path, requested_sheet, Reading::default())
}

fn load_as(path: &Path, requested_sheet: u32, reading: Reading) -> LoadOutcome {
    let fail = |stamp: Stamp, size: u64, reason: String| LoadOutcome {
        stamp,
        file_size: size,
        result: Err(LoadError::Failed(reason)),
    };
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) => {
            return fail(
                Stamp::default(),
                0,
                crate::file_watch::short_error(&err.to_string(), "Unable to open spreadsheet"),
            );
        }
    };
    if !meta.is_file() {
        return fail(Stamp::default(), 0, "Not a regular file".to_owned());
    }
    let file_size = meta.len();
    let stamp = Stamp::read(path);
    if file_size == 0 {
        return fail(stamp, file_size, "File is empty".to_owned());
    }

    // Delimited text (CSV/TSV) parses through the core delimiter parser
    // into a single sheet named after the file.
    if matches!(
        omni_core::viewer::spreadsheet_format_from_extension(path),
        Some("CSV") | Some("TSV")
    ) {
        return load_delimited_sheet(path, stamp, file_size, reading);
    }

    let mut workbook = match open_workbook_auto(path) {
        Ok(workbook) => workbook,
        Err(err) => {
            let reason =
                crate::file_watch::short_error(&err.to_string(), "Unable to open spreadsheet");
            let reason = if reason == "Cannot detect file format" {
                "Not a valid spreadsheet".to_owned()
            } else {
                reason
            };
            return fail(stamp, file_size, reason);
        }
    };
    let container = match &workbook {
        calamine::Sheets::Xls(_) => WorkbookContainer::Xls,
        calamine::Sheets::Xlsx(_) => WorkbookContainer::Xlsx,
        calamine::Sheets::Xlsb(_) => WorkbookContainer::Xlsb,
        calamine::Sheets::Ods(_) => WorkbookContainer::Ods,
    };
    let sheet_names = workbook.sheet_names();
    if sheet_names.is_empty() {
        return fail(stamp, file_size, "Workbook contains no sheets".to_owned());
    }
    let active_sheet = requested_sheet.min((sheet_names.len() - 1) as u32);
    let range = match workbook.worksheet_range_at(active_sheet as usize) {
        Some(Ok(range)) => range,
        Some(Err(err)) => {
            return fail(
                stamp,
                file_size,
                crate::file_watch::short_error(&err.to_string(), "Unable to open spreadsheet"),
            );
        }
        None => return fail(stamp, file_size, "Worksheet not found".to_owned()),
    };

    let active = &sheet_names[active_sheet as usize];
    // Formula and cached result ranges can have different origins or no overlap.
    let formulas = workbook.worksheet_formula(active);
    let bounds = formulas
        .as_ref()
        .ok()
        .and_then(|f| Some((f.start()?, f.end()?)));
    let (start, rows, cols) = match (range.start(), range.end(), bounds) {
        (Some(a), Some(b), Some((c, d))) => {
            let start = (a.0.min(c.0), a.1.min(c.1));
            (
                start,
                b.0.max(d.0) - start.0 + 1,
                b.1.max(d.1) - start.1 + 1,
            )
        }
        (Some(a), Some(b), _) | (_, _, Some((a, b))) => (a, b.0 - a.0 + 1, b.1 - a.1 + 1),
        _ => ((0, 0), 0, 0),
    };
    let box_cells = rows as u64 * cols as u64;
    if box_cells > MAX_SHEET_CELLS {
        return LoadOutcome {
            stamp,
            file_size,
            result: Err(LoadError::TooLarge { cells: box_cells }),
        };
    }

    let mut inventory = Inventory::default();
    let has_formulas = match formulas {
        Ok(f) => {
            let origin = f.start().unwrap_or_default();
            for (r, c, val) in f.used_cells() {
                inventory.formulas.insert(
                    (origin.0 + r as u32, origin.1 + c as u32),
                    format!("={}", val.trim_start_matches('=')),
                );
            }
            !inventory.formulas.is_empty()
        }
        Err(_) => true,
    };
    inventory.hidden = workbook
        .sheets_metadata()
        .iter()
        .filter(|s| s.visible != calamine::SheetVisible::Visible)
        .map(|s| s.name.clone())
        .collect();
    inventory.concealed = hidden::read(
        path,
        &active,
        start.0..start.0 + rows as u32,
        start.1..start.1 + cols as u32,
    );
    inventory.names = workbook
        .defined_names()
        .iter()
        .map(|(n, v)| format!("{n} = {v}"))
        .collect();
    if let calamine::Sheets::Xlsx(book) = &mut workbook {
        inventory.merges = book.worksheet_merge_cells(active).and_then(Result::ok);
    }
    if matches!(container, WorkbookContainer::Xlsx | WorkbookContainer::Xlsb) {
        inventory.links = fs::File::open(path)
            .ok()
            .and_then(|f| zip::ZipArchive::new(f).ok())
            .map(|z| {
                z.file_names()
                    .filter(|n| n.starts_with("xl/externalLinks/externalLink"))
                    .count()
            });
    }
    inventory.macros = match workbook.vba_project() {
        Some(Ok(project)) => format!("Inactive · {}", project.get_module_names().join(", ")),
        Some(Err(_)) => "Inactive · unreadable VBA".into(),
        None => "No VBA detected".into(),
    };
    let mut grid = Vec::with_capacity(rows as usize);
    let mut used_cells = 0u64;
    let exact_box = range.start() == Some(start)
        && range.height() == rows as usize
        && range.width() == cols as usize;
    if exact_box {
        // Direct row iteration avoids per-cell `(r, c)` bounds arithmetic
        // across up to 2M cells.
        for src_row in range.rows() {
            let mut row = Vec::with_capacity(cols as usize);
            for value in src_row {
                let cell = format_value(value).unwrap_or_else(SheetCell::blank);
                if !cell.text.is_empty() {
                    used_cells += 1;
                }
                row.push(cell);
            }
            grid.push(row);
        }
    } else {
        for r in 0..rows {
            let mut row = Vec::with_capacity(cols as usize);
            for c in 0..cols {
                let cell = range
                    .get_value((start.0 + r, start.1 + c))
                    .and_then(format_value)
                    .unwrap_or_else(SheetCell::blank);
                if !cell.text.is_empty() {
                    used_cells += 1;
                }
                row.push(cell);
            }
            grid.push(row);
        }
    }

    LoadOutcome {
        stamp,
        file_size,
        result: Ok((
            active_sheet,
            Arc::new(LoadedSheet {
                sheet_names,
                start,
                rows,
                cols,
                grid,
                used_cells,
                container,
                has_formulas,
                inventory,
                delimited: None,
                preview: false,
            }),
        )),
    }
}

/// Parse a delimited-text file into a single-sheet grid. The stale sheet
/// index clamps to the one sheet; the cell cap yields the workbook path's
/// same too-large outcome.
fn load_delimited_sheet(
    path: &Path,
    stamp: Stamp,
    file_size: u64,
    reading: Reading,
) -> LoadOutcome {
    let fail = |reason: String| LoadOutcome {
        stamp,
        file_size,
        result: Err(LoadError::Failed(reason)),
    };
    let read = fs::read(path).map_err(anyhow::Error::from).and_then(|raw| {
        let (text, encoding) = SourceEncoding::read(&raw, reading.encoding)?;
        Ok((raw, text, encoding))
    });
    let (raw, text, encoding) = match read {
        Ok(read) => read,
        Err(err) => {
            return fail(crate::file_watch::short_error(
                &err.to_string(),
                "Unable to open spreadsheet",
            ));
        }
    };
    match omni_core::csv::parse_with_delimiter(&text, MAX_SHEET_CELLS, reading.delimiter) {
        omni_core::csv::CsvParse::TooLarge { cells } => LoadOutcome {
            stamp,
            file_size,
            result: Err(LoadError::TooLarge { cells }),
        },
        omni_core::csv::CsvParse::Table(table) => {
            let name = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "sheet".to_owned());
            let rows = table.rows.len() as u32;
            let cols = table.rows.first().map(|r| r.len()).unwrap_or(0) as u32;
            let mut grid = Vec::with_capacity(table.rows.len());
            let mut used_cells = 0u64;
            for r in table.rows {
                let mut row = Vec::with_capacity(r.len());
                for cell in r {
                    if !cell.is_empty() {
                        used_cells += 1;
                    }
                    let numeric_value = cell.parse::<f64>().ok().filter(|value| value.is_finite());
                    row.push(SheetCell {
                        text: cell,
                        numeric: numeric_value.is_some(),
                        kind: CellKind::Text,
                    });
                }
                grid.push(row);
            }
            LoadOutcome {
                stamp,
                file_size,
                result: Ok((
                    // One sheet: any stale saved index clamps to 0.
                    0u32,
                    Arc::new(LoadedSheet {
                        sheet_names: vec![name],
                        start: (0, 0),
                        rows,
                        cols,
                        grid,
                        used_cells,
                        container: WorkbookContainer::Delimited,
                        has_formulas: false,
                        inventory: Inventory::default(),
                        preview: false,
                        delimited: Some(Delimited {
                            source: text.into(),
                            raw: raw.into(),
                            encoding,
                            delimiter: table.delimiter,
                            ragged: table
                                .layout
                                .fields
                                .iter()
                                .filter(|f| f.len() != cols as usize)
                                .count(),
                            layout: table.layout.into(),
                            shape: omni_core::csv::CsvShape::new(rows as usize, cols as usize),
                        }),
                    }),
                )),
            }
        }
    }
}

struct VisibilityTracker {
    weak: WeakEntity<SheetView>,
}

impl UniformListDecoration for VisibilityTracker {
    fn compute(
        &self,
        visible_range: Range<usize>,
        bounds: Bounds<Pixels>,
        scroll_offset: Point<Pixels>,
        item_height: Pixels,
        item_count: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let _ = self.weak.update(cx, |this, cx| {
            this.on_list_visible_window(
                visible_range,
                bounds,
                scroll_offset,
                item_height,
                item_count,
                window,
                cx,
            );
        });
        div().into_any_element()
    }
}

fn selection_tsv<'a>(
    rows: &[usize],
    cols: Range<usize>,
    value: impl Fn(usize, usize) -> &'a str,
) -> String {
    let rows: Vec<Vec<_>> = rows
        .iter()
        .map(|&r| cols.clone().map(|c| value(r, c).to_string()).collect())
        .collect();
    let mut text = omni_core::csv::serialize_delimited(&rows, '\t');
    text.pop();
    text
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    None,
    Tools,
    Record,
    Source,
    Export,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scope {
    Selection,
    Visible,
    #[default]
    Sheet,
    Workbook,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Format {
    #[default]
    Csv,
    Tsv,
    Json,
    Jsonl,
    Markdown,
    Html,
    Xlsx,
    Ods,
    Pdf,
}

impl Format {
    fn ext(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
            Self::Jsonl => "jsonl",
            Self::Markdown => "md",
            Self::Html => "html",
            Self::Xlsx => "xlsx",
            Self::Ods => "ods",
            Self::Pdf => "pdf",
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Export {
    scope: Scope,
    format: Format,
    nulls: bool,
    letters: bool,
    all_text: bool,
    /// PDF only.
    orientation: Orientation,
    /// PDF only: wide tables continue on more pages instead of shrinking.
    split_columns: bool,
}

struct ExportData<'a> {
    sheet: &'a LoadedSheet,
    edits: &'a SheetEdits,
    index: u32,
    rows: &'a [usize],
    cols: Range<usize>,
    header: bool,
}

/// HTML-escaped cell text with visible line breaks.
fn escaped_html(text: &str) -> String {
    omni_core::web_pdf::escape_html(text).replace('\n', "<br>")
}

impl ExportData<'_> {
    fn value(&self, r: usize, c: usize) -> &str {
        self.sheet.value(self.edits, self.index, r, c)
    }

    fn keys(&self, letters: bool) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        self.cols
            .clone()
            .map(|c| {
                let raw = if self.header && !letters {
                    self.value(0, c)
                } else {
                    ""
                };
                let key = if raw.is_empty() {
                    column_label(self.sheet.start.1 + c as u32)
                } else {
                    raw.to_owned()
                };
                let mut unique = key.clone();
                let mut i = 1;
                while !seen.insert(unique.clone()) {
                    i += 1;
                    unique = format!("{key}_{i}");
                }
                unique
            })
            .collect()
    }

    fn encode(&self, options: Export, preview: bool) -> anyhow::Result<Vec<u8>> {
        use std::fmt::Write;
        let mut rows = self.rows;
        if preview {
            rows = &rows[..rows.len().min(4)];
        }
        let row = |r| {
            self.cols
                .clone()
                .map(|c| self.value(r, c).to_owned())
                .collect::<Vec<_>>()
        };
        if options.format == Format::Xlsx && !preview {
            anyhow::ensure!(
                rows.len() <= 1_048_576 && self.cols.len() <= 16_384,
                "Range exceeds XLSX limits"
            );
            let mut book = rust_xlsxwriter::Workbook::new();
            let ws = book.add_worksheet();
            for (i, &r) in rows.iter().enumerate() {
                for (j, c) in self.cols.clone().enumerate() {
                    let cell = &self.sheet.grid[r][c];
                    let text = self.value(r, c);
                    let (i, j) = (i as u32, j as u16);
                    if !options.all_text && text == cell.text {
                        match cell.kind {
                            CellKind::Number(n) => {
                                ws.write_number(i, j, n)?;
                                continue;
                            }
                            CellKind::Bool(b) => {
                                ws.write_boolean(i, j, b)?;
                                continue;
                            }
                            _ => {}
                        }
                    }
                    // Always write text literally, even if it starts with '='.
                    if !text.is_empty() {
                        ws.write_string(i, j, text)?;
                    }
                }
            }
            return Ok(book.save_to_buffer()?);
        }
        if options.format == Format::Ods && !preview {
            use omni_core::ods_write::{self, Cell};
            let cell = |r: usize, c: usize| {
                let cell = &self.sheet.grid[r][c];
                let text = self.value(r, c);
                if options.all_text || text != cell.text {
                    Cell::Text(text.to_owned())
                } else {
                    cell.typed()
                }
            };
            return ods_write::write(&[ods_write::Sheet {
                name: self
                    .sheet
                    .sheet_names
                    .get(self.index as usize)
                    .cloned()
                    .unwrap_or_default(),
                rows: rows
                    .iter()
                    .map(|&r| self.cols.clone().map(|c| cell(r, c)).collect())
                    .collect(),
            }]);
        }
        let mut out = String::new();
        match options.format {
            Format::Csv | Format::Tsv | Format::Xlsx | Format::Ods | Format::Pdf => {
                anyhow::ensure!(
                    preview || options.format != Format::Pdf,
                    "PDF renders in WebKit"
                );
                let delimiter = if matches!(options.format, Format::Csv | Format::Pdf) {
                    ','
                } else {
                    '\t'
                };
                for &r in rows {
                    out.push_str(&omni_core::csv::serialize_delimited(&[row(r)], delimiter));
                }
            }
            Format::Json | Format::Jsonl => {
                let keys = self.keys(options.letters);
                let array = options.format == Format::Json;
                if array {
                    out.push('[');
                }
                for (i, &r) in rows.iter().filter(|&&r| !self.header || r != 0).enumerate() {
                    if array && i > 0 {
                        out.push(',');
                    }
                    let mut record = serde_json::Map::new();
                    for (key, c) in keys.iter().zip(self.cols.clone()) {
                        let v = self.value(r, c);
                        let cell = &self.sheet.grid[r][c];
                        let typed = (!options.all_text && v == cell.text)
                            .then(|| cell.json())
                            .flatten();
                        record.insert(
                            key.clone(),
                            match typed {
                                Some(typed) => typed,
                                None if options.nulls && v.is_empty() => serde_json::Value::Null,
                                None => v.into(),
                            },
                        );
                    }
                    writeln!(out, "{}", serde_json::Value::Object(record))?;
                }
                if array {
                    out.push(']');
                }
            }
            Format::Html => {
                out.push_str("<!doctype html><meta charset=\"utf-8\"><table>\n");
                for &r in rows {
                    let tag = if self.header && r == 0 { "th" } else { "td" };
                    out.push_str("<tr>");
                    for c in self.cols.clone() {
                        write!(out, "<{tag}>{}</{tag}>", escaped_html(self.value(r, c)))?;
                    }
                    out.push_str("</tr>\n");
                }
                out.push_str("</table>\n");
            }
            Format::Markdown => {
                let line = |cells: Vec<String>| {
                    format!(
                        "| {} |\n",
                        cells
                            .iter()
                            .map(|s| escaped_html(s).replace('\\', "\\\\").replace('|', "\\|"))
                            .collect::<Vec<_>>()
                            .join(" | ")
                    )
                };
                out.push_str(&line(self.keys(false)));
                out.push_str(&line(vec!["---".to_owned(); self.cols.len()]));
                for &r in rows.iter().filter(|&&r| !self.header || r != 0) {
                    out.push_str(&line(row(r)));
                }
            }
        }
        Ok(out.into_bytes())
    }
}

/// `Convert…` from the saved file (#625): one worksheet, every row and column.
pub(crate) fn convert_file(
    source: &Path,
    target: omni_core::convert::FormatId,
    sheet: u32,
    header: bool,
    staged: &Path,
) -> anyhow::Result<()> {
    use omni_core::convert::FormatId;
    let format = match target {
        FormatId::Csv => Format::Csv,
        FormatId::Tsv => Format::Tsv,
        FormatId::Json => Format::Json,
        FormatId::JsonLines => Format::Jsonl,
        FormatId::Markdown => Format::Markdown,
        FormatId::Html => Format::Html,
        FormatId::Xlsx => Format::Xlsx,
        FormatId::Ods => Format::Ods,
        _ => anyhow::bail!("Spreadsheets cannot export {}", target.label()),
    };
    let (index, loaded) = load_workbook_sheet(source, sheet)
        .result
        .map_err(|err| anyhow::Error::msg(err.reason()))?;
    let rows = (0..loaded.rows as usize).collect::<Vec<_>>();
    anyhow::ensure!(!rows.is_empty() && loaded.cols > 0, "Empty sheet");
    let edits = SheetEdits::default();
    let data = ExportData {
        sheet: &loaded,
        edits: &edits,
        index,
        rows: &rows,
        cols: 0..loaded.cols as usize,
        header,
    };
    let options = Export {
        format,
        ..Export::default()
    };
    fs::write(staged, data.encode(options, false)?)?;
    Ok(())
}

fn publish_export(
    path: &Path,
    index: u32,
    format: Format,
    bytes: &[u8],
) -> anyhow::Result<PathBuf> {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let requested = path.with_file_name(format!("{stem}-sheet-{}.{}", index + 1, format.ext()));
    let stage = omni_core::jobs::JobStage::beside(&requested)?;
    let staged = stage.file("sheet");
    fs::write(&staged, bytes)?;
    Ok(omni_core::jobs::publish_no_clobber(
        &staged,
        &requested,
        omni_core::jobs::Collision::NumberFrom(2),
    )?)
}

impl SheetView {
    fn export_bounds(&self) -> Option<(Range<usize>, Range<usize>)> {
        let sheet = self.loaded.as_ref()?;
        match self.export.scope {
            Scope::Selection => self
                .selection_bounds()
                .map(|(r, s, c, d)| (r..s + 1, c..d + 1)),
            Scope::Visible => Some((0..self.order.len(), 0..sheet.cols as usize)),
            _ => Some((0..sheet.rows as usize, 0..sheet.cols as usize)),
        }
    }

    #[cfg(test)]
    pub(crate) fn export_copy_for_test(&mut self, cx: &mut Context<Self>) {
        self.export_copy(cx);
    }

    /// The worksheet and header choice `Convert…` exports.
    pub(crate) fn export_target(&self) -> (u32, bool) {
        (self.sheet, self.header)
    }

    /// Whether there is a grid to export.
    pub(crate) fn is_loaded(&self) -> bool {
        self.loaded.is_some()
    }

    fn export_copy(&mut self, cx: &mut Context<Self>) {
        if self.export.format == Format::Pdf {
            return self.write_pdf(None, cx);
        }
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        let Some((rows, cols)) = self.export_bounds() else {
            self.save_status = Some("Select a range first".into());
            cx.notify();
            return;
        };
        let path = self.path.clone();
        let options = self.export;
        let active = self.sheet;
        let edits = self.edits.snapshot();
        let order = self.order.clone();
        let header = self.header;
        let generation = self.shell.watch.generation();
        let stamp = self.loaded_stamp;
        let revision_slot: Arc<std::sync::Mutex<Option<u64>>> = Default::default();
        let revision_writer = revision_slot.clone();
        let status_slot: Arc<std::sync::Mutex<Option<String>>> = Default::default();
        let status_writer = status_slot.clone();
        let managed = omni_core::jobs::Job::new(
            omni_core::jobs::JobKind::Convert,
            omni_core::jobs::ConcurrencyClass::CpuBounded,
            "Export spreadsheet copy",
            vec![path],
            move |ctx, src| {
                let mut written = Vec::new();
                let workbook = options.scope == Scope::Workbook;
                let count = if workbook {
                    loaded.sheet_names.len() as u32
                } else {
                    1
                };
                let indices = if workbook {
                    0..count
                } else {
                    active..active + 1
                };
                for (step, index) in indices.enumerate() {
                    if ctx.is_cancelled() {
                        return Err("Cancelled".into());
                    }
                    ctx.step(format!("Sheet {}", index + 1));
                    ctx.fraction(step as f32 / count.max(1) as f32);
                    let write = || -> anyhow::Result<PathBuf> {
                        let sheet = if index == active {
                            loaded.clone()
                        } else {
                            crate::file_watch::check_save_conflict(src, stamp)
                                .map_err(anyhow::Error::msg)?;
                            let (actual, s) = load_workbook_sheet(src, index)
                                .result
                                .map_err(|err| anyhow::Error::msg(err.reason()))?;
                            anyhow::ensure!(
                                actual == index && s.sheet_names == loaded.sheet_names,
                                "Workbook changed"
                            );
                            crate::file_watch::check_save_conflict(src, stamp)
                                .map_err(anyhow::Error::msg)?;
                            s
                        };
                        let source_rows;
                        let (indices, cols) = match options.scope {
                            Scope::Visible | Scope::Selection => {
                                (&order[rows.clone()], cols.clone())
                            }
                            _ => {
                                source_rows = (0..sheet.rows as usize).collect::<Vec<_>>();
                                (&source_rows[..], 0..sheet.cols as usize)
                            }
                        };
                        anyhow::ensure!(
                            !indices.is_empty() && !cols.is_empty(),
                            "Empty sheet or range"
                        );
                        let data = ExportData {
                            sheet: &sheet,
                            edits: &edits,
                            index,
                            rows: indices,
                            cols,
                            header,
                        };
                        anyhow::ensure!(!ctx.is_cancelled(), "Cancelled");
                        let bytes = data.encode(options, false)?;
                        anyhow::ensure!(!ctx.is_cancelled(), "Cancelled");
                        let out = publish_export(src, index, options.format, &bytes)?;
                        ctx.record(omni_core::jobs::JobItemOutcome::Written {
                            source: src.to_path_buf(),
                            output: out.clone(),
                            bytes: bytes.len() as u64,
                        });
                        Ok(out)
                    };
                    match write() {
                        Ok(p) => written.push(p),
                        Err(e) => {
                            let msg = format!(
                                "Export stopped at sheet {} · {} written · {e}",
                                index + 1,
                                written.len()
                            );
                            *status_writer.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(msg.clone());
                            return Err(msg);
                        }
                    }
                }
                let complete = matches!(options.scope, Scope::Sheet | Scope::Workbook)
                    .then_some(edits.revision());
                let msg = format!(
                    "Exported {} file(s) · revision {} · {}",
                    written.len(),
                    edits.revision(),
                    written[0].display()
                );
                *revision_writer.lock().unwrap_or_else(|e| e.into_inner()) = complete;
                *status_writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
                ctx.completion_message(msg);
                Ok(())
            },
        );
        let (job_id, rx) = crate::jobs::JobManager::global(cx)
            .update(cx, |jobs, cx| jobs.submit_observed(managed, cx));
        self.shell.load.exporting = Some(job_id);
        self.save_status = Some("Exporting values…".into());
        cx.spawn(async move |weak, cx| {
            let Ok(outcome) = rx.await else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.shell.load.exporting = None;
                if this.shell.watch.fresh(generation) {
                    match outcome.state {
                        omni_core::jobs::JobState::Succeeded => {
                            this.exported_revision = revision_slot
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .take();
                            this.save_status = status_slot
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .take()
                                .or(outcome.message);
                        }
                        omni_core::jobs::JobState::Cancelled => {
                            this.save_status = Some("Export cancelled".into());
                        }
                        _ => {
                            this.exported_revision = None;
                            this.save_status = status_slot
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .take()
                                .or(outcome.first_error);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

pub struct SheetView {
    loaded_stamp: Option<crate::file_watch::Stamp>,
    /// The delimited file's bytes as last loaded or saved. The stamp only
    /// samples content, so saves compare these before replacing the file.
    disk_source: Option<Arc<[u8]>>,
    exported_revision: Option<u64>,
    path: PathBuf,
    sheet: u32,
    zoom: omni_core::ZoomState,
    pub(crate) shell: crate::viewer_shell::ViewerShell,
    scroll: UniformListScrollHandle,
    viewport_bounds: Bounds<Pixels>,
    scroll_offset: Point<Pixels>,
    loaded: Option<Arc<LoadedSheet>>,
    /// Selection in visual order, offset by the used-range origin. Always
    /// resolve through `order` before reading or writing the source grid.
    selection: Option<(CellRef, CellRef)>,
    drag_last: Option<CellRef>,
    editing: bool,
    edits: omni_core::sheet_edit::SheetEdits,
    edit_input: gpui::Entity<gpui_component::input::InputState>,
    save_status: Option<String>,
    edit_target: Option<(usize, usize)>,
    edit_subscription: Option<gpui::Subscription>,
    /// The in-flight inline cell edit (#417). `Some` exactly while the
    /// shared per-target input is open; commit and cancel decisions come
    /// from the pure `CellEditSession` in omni-core.
    cell_edit: Option<omni_core::sheet_edit::CellEditSession>,
    order: Arc<Vec<usize>>,
    /// Per-column logical widths (#528): drag-resized, autofit on
    /// double-click, reset on every reopen, never persisted.
    col_widths: omni_core::sheet_edit::ColumnWidths,
    /// The in-flight header-border drag: `(col, start pointer x, start
    /// width)`; a double-click on the border autofits instead.
    resize_drag: Option<(usize, f64, f64)>,
    /// Pre-op grid snapshots for structural deletes (#529): undoing a
    /// delete restores the whole sheet wholesale. `Arc` clones, so they
    /// cost nothing until a delete actually happens.
    struct_snapshots: Vec<Arc<LoadedSheet>>,
    /// The sheet as loaded, for discarding structural edits wholesale.
    pristine: Option<Arc<LoadedSheet>>,
    /// Cached find matches over the visible order (#530), invalidated by
    /// query, order or edit revision changes.
    find_cache: std::cell::RefCell<Option<(FindCacheKey, Arc<FindCache>)>>,
    /// Ordered per-column predicates (#526); viewer runtime state, never
    /// persisted.
    filters: omni_core::sheet_edit::SheetFilters,
    /// The operator the Tools panel's filter composer offers next.
    filter_op: omni_core::sheet_edit::FilterOp,
    /// The predicate the composer is editing, if any.
    filter_edit: Option<usize>,
    sort: Option<(usize, bool)>,
    header: bool,
    formulas: bool,
    reading: Reading,
    /// The go-to-address draft (#531); runtime-only.
    go_to_input: gpui::Entity<gpui_component::input::InputState>,
    query: gpui::Entity<gpui_component::input::InputState>,
    /// The filter composer's operand input (Tools panel, #526).
    filter_input: gpui::Entity<gpui_component::input::InputState>,
    panel: Panel,
    export: Export,
    paste: Vec<Vec<String>>,
    selection_cache: std::cell::RefCell<Option<((CellRef, CellRef), u64, String)>>,
}

impl SheetView {
    pub fn new(
        path: PathBuf,
        sheet: u32,
        zoom: omni_core::ZoomState,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let edit_input = cx.new(|cx| gpui_component::input::InputState::new(window, cx));
        let shell = crate::viewer_shell::ViewerShell::new(&path, on_command, cx);
        let query =
            cx.new(|cx| gpui_component::input::InputState::new(window, cx).placeholder("Find"));
        // Typing repaints so the count and highlights track the field (#530).
        cx.subscribe(&query, |_, _, event, cx| {
            if matches!(event, gpui_component::input::InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            path,
            sheet,
            zoom,
            shell,
            scroll: UniformListScrollHandle::new(),
            viewport_bounds: Bounds::default(),
            scroll_offset: Point::default(),
            loaded: None,
            selection: None,
            drag_last: None,
            editing: false,
            edits: omni_core::sheet_edit::SheetEdits::new(),
            edit_input,
            save_status: None,
            loaded_stamp: None,
            disk_source: None,
            exported_revision: None,
            edit_target: None,
            edit_subscription: None,
            cell_edit: None,
            order: Arc::default(),
            col_widths: omni_core::sheet_edit::ColumnWidths::new(0, COL_WIDTH),
            resize_drag: None,
            struct_snapshots: Vec::new(),
            pristine: None,
            find_cache: Default::default(),
            filters: omni_core::sheet_edit::SheetFilters::new(),
            filter_op: omni_core::sheet_edit::FilterOp::Gt,
            filter_edit: None,
            sort: None,
            header: false,
            formulas: false,
            reading: Reading::default(),
            query,
            go_to_input: cx.new(|cx| {
                gpui_component::input::InputState::new(window, cx).placeholder("Go to · B412")
            }),
            filter_input: cx.new(|cx| {
                gpui_component::input::InputState::new(window, cx)
                    .placeholder("Operand · 100 or 2024-01-01")
            }),
            panel: Panel::None,
            export: Export::default(),
            paste: Vec::new(),
            selection_cache: Default::default(),
        };
        this.reload(window, cx);
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            |this, w, cx| {
                if this.shell.skip_reload(this.edits.is_dirty()) {
                    this.save_status =
                        Some("File changed on disk · export a copy to retain edits".into());
                    cx.notify();
                    return;
                }
                this.reload(w, cx);
            },
        );
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.reading = Reading::default();
            self.shell.watch.set_path(self.path.clone());
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Sheet {
                sheet: self.sheet,
                zoom: self.zoom,
            },
        }
    }

    fn zoom_scale(&self) -> f64 {
        crate::viewer::doc_zoom_scale(&self.zoom)
    }

    fn on_scroll_wheel(
        &mut self,
        event: &gpui::ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::viewer::apply_doc_scroll_zoom(&mut self.zoom, event) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.shell.load.error.as_deref()
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        let format = spreadsheet_format_from_extension(&self.path)
            .unwrap_or("Sheet")
            .to_owned();
        let (active_sheet, rows, cols) = if let Some(loaded) = &self.loaded {
            (
                loaded.sheet_names.get(self.sheet as usize).cloned(),
                Some(loaded.rows as usize),
                Some(loaded.cols as usize),
            )
        } else {
            (None, None, None)
        };
        omni_core::tab_footer::TabSummary::Sheet {
            format,
            active_sheet,
            rows,
            cols,
            file_size: self.shell.load.file_size,
            has_size: (self.loaded.is_some()
                || !self.shell.load.probed
                || self.shell.load.error.is_some())
                && (self.shell.load.file_size > 0 || self.shell.load.error.is_none()),
        }
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".into(), name(&self.path)),
            (
                "Format".into(),
                spreadsheet_format_from_extension(&self.path)
                    .unwrap_or("Sheet")
                    .to_owned(),
            ),
        ];
        let scale = crate::viewer::doc_zoom_scale(&self.zoom);
        let pct = (scale * 100.0).round() as i64;
        rows.push((
            "Zoom".into(),
            if (scale - 1.0).abs() < 0.005 {
                "100% (1:1)".into()
            } else {
                format!("{pct}%")
            },
        ));
        if let Some(loaded) = &self.loaded {
            let names = &loaded.sheet_names;
            let listing = if names.len() <= MAX_SHEET_TABS_SHOWN {
                names.join(", ")
            } else {
                format!("{} sheets", names.len())
            };
            rows.push(("Sheets".into(), listing));
            let active = names
                .get(self.sheet as usize)
                .cloned()
                .unwrap_or_else(|| "-".into());
            rows.push(("Active".into(), active));
            rows.push((
                "Dimensions".into(),
                format!("{} × {} used", loaded.rows, loaded.cols),
            ));
            rows.push(("Loaded cells".into(), format!("{}", loaded.used_cells)));
            rows.push((
                "Save".into(),
                loaded
                    .refusal(&self.path)
                    .unwrap_or_else(|| "Preserve delimited source".into()),
            ));
            rows.push((
                "Visible rows".into(),
                format!("{} / {}", self.visible_rows(), loaded.rows),
            ));
            if let Some(label) = self.selection_label() {
                rows.push(("Selection".into(), label));
            }
            if let Some((r, c)) = self.selected_source() {
                let value = loaded.value(&self.edits, self.sheet, r, c);
                let cell = &loaded.grid[r][c];
                let kind = if value != cell.text {
                    "Edited text"
                } else {
                    match cell.kind {
                        CellKind::Text => "Text",
                        CellKind::Blank => "Blank",
                        CellKind::Bool(_) => "Boolean",
                        CellKind::Number(_) => "Number",
                        CellKind::Duration => "Duration",
                        CellKind::DateTime => "Date/time",
                        CellKind::Error => "Error",
                    }
                };
                rows.push((
                    "Cell".into(),
                    format!(
                        "{} · {kind}",
                        address((loaded.start.0 + r as u32, loaded.start.1 + c as u32))
                    ),
                ));
                rows.push(("Value".into(), value.chars().take(256).collect()));
                if let Some(f) = loaded.formula(r, c) {
                    rows.push(("Formula".into(), f.to_owned()));
                    rows.push(("Cached".into(), cell.text.clone()));
                }
                if self.header {
                    rows.push((
                        "Header".into(),
                        format!(
                            "{} → {}",
                            column_label(loaded.start.1 + c as u32),
                            loaded.value(&self.edits, self.sheet, 0, c)
                        ),
                    ));
                }
            }
            if let Some(data) = &loaded.delimited {
                let layout = &data.layout;
                let [lf, crlf, cr] = layout.endings;
                rows.extend([
                    (
                        "Separator".into(),
                        self.delimiter_label().unwrap_or_default().into(),
                    ),
                    ("Encoding".into(), data.encoding.label().into()),
                    (
                        "BOM".into(),
                        if data.source.starts_with('\u{feff}') {
                            "UTF-8"
                        } else if data.encoding.has_bom() {
                            data.encoding.label()
                        } else {
                            "None"
                        }
                        .into(),
                    ),
                    ("Endings".into(), format!("{lf} LF · {crlf} CRLF · {cr} CR")),
                    ("Quoted fields".into(), layout.quoted.to_string()),
                    ("Embedded tabs".into(), layout.embedded_tabs.to_string()),
                    ("Short records".into(), data.ragged.to_string()),
                    ("Invalid quotes".into(), layout.malformed.to_string()),
                    (
                        "Empty fields".into(),
                        format!("{} · no inferred nulls", layout.empty),
                    ),
                ]);
            } else {
                let info = &loaded.inventory;
                rows.push(("Container".into(), format!("{:?}", loaded.container)));
                rows.push((
                    "Formulas".into(),
                    if loaded.has_formulas && info.formulas.is_empty() {
                        "Unavailable".into()
                    } else {
                        info.formulas.len().to_string()
                    },
                ));
                rows.push(("VBA".into(), info.macros.clone()));
                if let Some(n) = info.links {
                    rows.push(("External links".into(), n.to_string()));
                }
                rows.push((
                    "Hidden sheets".into(),
                    if info.hidden.is_empty() {
                        "None detected".into()
                    } else {
                        info.hidden.join(", ")
                    },
                ));
                if let Some(merges) = &info.merges {
                    rows.push(("Merges".into(), merges.len().to_string()));
                    for m in merges.iter().take(20) {
                        rows.push((
                            "Merged range".into(),
                            format!("{}:{}", address(m.start), address(m.end)),
                        ));
                    }
                }
                if !info.names.is_empty() {
                    rows.push(("Names".into(), info.names.len().to_string()));
                    for name in info.names.iter().take(30) {
                        rows.push(("Defined name".into(), name.clone()));
                    }
                }
                if loaded.container == WorkbookContainer::Xls {
                    rows.push((
                        "Legacy XLS".into(),
                        "Dates decoded by calamine · embedded objects omitted".into(),
                    ));
                }
            }
        } else if self.shell.load.probed && self.shell.load.error.is_none() {
            return rows;
        }
        if self.shell.load.file_size > 0 || self.shell.load.error.is_none() {
            rows.push((
                "Size".into(),
                omni_core::tab_footer::format_bytes_verbose(self.shell.load.file_size),
            ));
        }
        rows
    }

    /// The spreadsheet viewer's own command surface, matched exhaustively
    /// over its sub-enum — no wildcard fallthrough over foreign viewer
    /// verbs.
    #[cfg(test)]
    pub(crate) fn export_panel_open(&self) -> bool {
        self.panel == Panel::Export
    }

    pub fn apply_sheet_command(
        &mut self,
        cmd: crate::viewer_commands::SheetCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::viewer_commands::SheetCommand;
        match cmd {
            SheetCommand::ExportCopy => {
                self.panel = Panel::Export;
                cx.notify();
            }
            SheetCommand::CopySelection => self.copy_selection(cx),
            SheetCommand::MoveSelection(dr, dc) => {
                let head = self
                    .selection
                    .map(|(_, head)| head)
                    .or_else(|| self.first_cell());
                let Some(next) = self.step_cell(head, dr, dc) else {
                    return;
                };
                self.selection = Some((next, next));
                self.reveal_cell(next);
                cx.notify();
            }
            SheetCommand::ExtendSelection(dr, dc) => {
                let head = self
                    .selection
                    .map(|(_, head)| head)
                    .or_else(|| self.first_cell());
                let Some(next) = self.step_cell(head, dr, dc) else {
                    return;
                };
                let anchor = self.selection.map(|(anchor, _)| anchor).unwrap_or(next);
                self.selection = Some((anchor, next));
                self.reveal_cell(next);
                cx.notify();
            }
            SheetCommand::ClearSelection => {
                // Escape with an open session cancels it (#419): after
                // Focus Grid the grid holds focus, and Escape cancels from
                // either surface. No session: clear the selection as before.
                if self.cell_edit.is_some() {
                    self.cancel_cell_edit(window, cx);
                } else if self.selection.take().is_some() {
                    cx.notify();
                }
            }
            SheetCommand::ToggleEdit => {
                self.editing = !self.editing;
                self.close_editor();
                self.formulas = false;
                self.paste.clear();
                if !self.editing {
                    self.refresh_order();
                }
                self.save_status = None;
                cx.notify();
            }
            SheetCommand::SaveEdits => {
                self.save_edits(cx).detach();
            }
            SheetCommand::ZoomIn => {
                crate::viewer::step_doc_zoom(&mut self.zoom, true);
                cx.notify();
            }
            SheetCommand::ZoomOut => {
                crate::viewer::step_doc_zoom(&mut self.zoom, false);
                cx.notify();
            }
            SheetCommand::ZoomBy(factor) => {
                if crate::viewer::apply_doc_pinch_zoom(&mut self.zoom, factor) {
                    cx.notify();
                }
            }
            SheetCommand::ZoomActual => {
                self.zoom.set_actual_size();
                cx.notify();
            }
            SheetCommand::CommitCellEditDown => {
                self.commit_cell_edit(Some(omni_core::sheet_edit::CommitMove::Down), window, cx)
            }
            SheetCommand::CommitCellEditRight => {
                self.commit_cell_edit(Some(omni_core::sheet_edit::CommitMove::Right), window, cx)
            }
            SheetCommand::CancelCellEdit => self.cancel_cell_edit(window, cx),
            SheetCommand::FocusFormulaBar => self.focus_formula_bar(window, cx),
            SheetCommand::FocusGrid => self.focus_grid(window, cx),
            SheetCommand::InsertRow => self.structural_from_selection(true, true, window, cx),
            SheetCommand::DeleteRow => self.structural_from_selection(true, false, window, cx),
            SheetCommand::InsertColumn => self.structural_from_selection(false, true, window, cx),
            SheetCommand::DeleteColumn => self.structural_from_selection(false, false, window, cx),
            SheetCommand::Undo => self.run_action(SheetAction::Undo, window, cx),
            SheetCommand::Redo => self.run_action(SheetAction::Redo, window, cx),
            SheetCommand::FindNext => self.step_find(true, cx),
            SheetCommand::FindPrevious => self.step_find(false, cx),
            SheetCommand::JumpEdge(dr, dc) => self.jump_edge(dr, dc, cx),
            SheetCommand::GoToCell => self.open_go_to(window, cx),
            SheetCommand::CommitGoTo => self.commit_go_to(window, cx),
            SheetCommand::FindAndSort => {
                self.run_action(SheetAction::Panel(Panel::Tools), window, cx)
            }
            SheetCommand::PasteTsv => self.run_action(SheetAction::Paste, window, cx),
        }
    }

    /// Home/End and ⌘+arrows (#531) over the visible grid.
    fn jump_edge(&mut self, dr: i32, dc: i32, cx: &mut Context<Self>) {
        let head = self
            .selection
            .map(|(_, head)| head)
            .or_else(|| self.first_cell());
        // A step far past either end clamps onto the edge.
        let far = |d: i32| d.signum() * i32::MAX;
        let Some(next) = self.step_cell(head, far(dr), far(dc)) else {
            return;
        };
        self.selection = Some((next, next));
        self.reveal_cell(next);
        cx.notify();
    }

    fn open_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loaded.is_none() {
            return;
        }
        if self.cell_edit.is_some() {
            self.commit_cell_edit(None, window, cx);
        }
        self.panel = Panel::Tools;
        self.go_to_input
            .update(cx, |input, cx| input.set_text("", window, cx));
        // Deferred: the palette refocuses the tab after running a command,
        // and the field must win that.
        cx.defer_in(window, |this, window, cx| {
            this.go_to_input
                .update(cx, |input, cx| input.focus(window, cx));
        });
        cx.notify();
    }

    fn commit_go_to(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.loaded.clone() else {
            return;
        };
        let text = self.go_to_input.read(cx).value().to_string();
        let Some(target) = omni_core::sheet_edit::parse_cell_address(&text) else {
            self.save_status = Some("Type a cell address such as B412".into());
            cx.notify();
            return;
        };
        let Some((row, col)) = omni_core::sheet_edit::go_to_target(
            &self.order,
            sheet.start,
            sheet.rows as usize,
            sheet.cols as usize,
            target,
        ) else {
            self.save_status = Some("No visible cells".into());
            cx.notify();
            return;
        };
        let cell = (sheet.start.0 + row as u32, sheet.start.1 + col as u32);
        self.selection = Some((cell, cell));
        self.reveal_cell(cell);
        self.save_status = None;
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// Address and full effective value of the selection head (#532).
    fn active_cell_detail(&self) -> Option<(String, String)> {
        let sheet = self.loaded.as_ref()?;
        self.selection?;
        let (r, c) = self.selected_source()?;
        Some((
            address((sheet.start.0 + r as u32, sheet.start.1 + c as u32)),
            self.display_value(sheet, r, c).to_owned(),
        ))
    }

    fn selected_source(&self) -> Option<(usize, usize)> {
        let sheet = self.loaded.as_ref()?;
        let head = self
            .selection
            .map(|(_, h)| h)
            .or_else(|| self.first_cell())?;
        Some((
            *self.order.get((head.0 - sheet.start.0) as usize)?,
            (head.1 - sheet.start.1) as usize,
        ))
    }

    // Each input owns exactly one source coordinate, including in a sorted
    // view. A fresh input keeps text undo from crossing cell boundaries.
    // The editor exists only while a `CellEditSession` is open: typing a
    // printable character on the focused grid opens it seeded (#417), and
    // commit/cancel close it. Nothing writes through `set_cell` until the
    // commit decision, so Escape restores by never having applied.
    fn open_editor(
        &mut self,
        session: omni_core::sheet_edit::CellEditSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.loaded.as_ref().is_some_and(|s| s.preview) {
            self.save_status = Some("Loading full workbook before editing…".into());
            cx.notify();
            return;
        }
        self.close_editor();
        let (_, r, c) = session.target();
        let value = session.draft().to_owned();
        self.cell_edit = Some(session);
        self.edit_target = Some((r, c));
        self.paste.clear();
        self.edit_input =
            cx.new(|cx| gpui_component::input::InputState::new(window, cx).default_value(value));
        self.edit_input.update(cx, |input, cx| {
            // Focus without selecting the preserved text or the typed seed.
            input.set_cursor_position(
                gpui_component::input::Position::new(0, u32::MAX),
                window,
                cx,
            );
        });
        self.edit_subscription = Some(cx.subscribe(
            &self.edit_input,
            move |this, input, event, cx| {
                // The draft lives in the session until commit; no write
                // path touches `SheetEdits` while the edit is open.
                if matches!(event, gpui_component::input::InputEvent::Change)
                    && let Some(session) = &mut this.cell_edit
                {
                    session.set_draft(input.read(cx).value().to_string());
                }
            },
        ));
    }

    fn close_editor(&mut self) {
        self.cell_edit = None;
        self.edit_target = None;
        self.edit_subscription = None;
    }

    /// Type-to-edit start (#417): only in Edit mode, only while the sheet
    /// grid holds focus, and only with no edit in progress. Printable
    /// characters are not keystroke-bindable in the registry, so this is
    /// an `on_key_down` listener on the sheet surface rather than a
    /// keymap binding.
    fn on_surface_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editing || self.cell_edit.is_some() {
            return;
        }
        if !self.shell.focus.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }
        let key = keystroke.key.as_str();
        let seed = match key {
            "space" => ' ',
            k if k.chars().count() == 1 => k.chars().next().unwrap(),
            _ => return,
        };
        let seed = if keystroke.modifiers.shift {
            seed.to_ascii_uppercase()
        } else {
            seed
        };
        let Some((r, c)) = self.selected_source() else {
            return;
        };
        let Some(loaded) = &self.loaded else {
            return;
        };
        let current = loaded.value(&self.edits, self.sheet, r, c).to_owned();
        let session = omni_core::sheet_edit::CellEditSession::seeded(
            self.sheet as usize,
            r,
            c,
            &current,
            seed,
        );
        self.open_editor(session, window, cx);
        cx.notify();
    }

    /// Commit decision executed: write once through `SheetEdits::set_cell`,
    /// then move the selection through the visual order when the pure
    /// `commit_move` says so. Enter/Tab refocus the grid so typing starts
    /// the next edit.
    fn commit_cell_edit(
        &mut self,
        direction: Option<omni_core::sheet_edit::CommitMove>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cell_edit.is_none() {
            return;
        }
        let Some((r, c)) = self.write_cell_edit(cx) else {
            window.focus(&self.shell.focus, cx);
            return;
        };
        // An edit that filtered its own row out already left the selection
        // on the row that took its place.
        if let Some(direction) = direction
            && let Some(sheet) = &self.loaded
            && let Some((visual_row, _source_row, col)) = omni_core::sheet_edit::commit_move(
                &self.order,
                r,
                c,
                sheet.cols as usize,
                direction,
            )
        {
            let head = (
                sheet.start.0 + visual_row as u32,
                sheet.start.1 + col as u32,
            );
            self.selection = Some((head, head));
            self.reveal_cell(head);
        }
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// Write the open cell edit, if any, and close its editor. The caller
    /// settles focus. Returns the cell it was on.
    fn write_cell_edit(&mut self, cx: &mut Context<Self>) -> Option<(usize, usize)> {
        let mut session = self.cell_edit.take()?;
        // The Change subscription keeps the session draft in sync; reading
        // the input here is the final word at commit time.
        session.set_draft(self.edit_input.read(cx).value().to_string());
        let (_, r, c) = session.target();
        // An untouched raw seed (#419): Enter on a session opened on a
        // formula cell must not overwrite the cached result with the
        // literal formula text, so the commit is a cancel-equivalent.
        if self
            .loaded
            .as_ref()
            .is_some_and(|sheet| session.unchanged_raw_commit(&sheet.grid[r][c].text))
        {
            let _ = session.cancel();
            self.close_editor();
            self.paste.clear();
            cx.notify();
            return None;
        }
        let (_, _, _, value) = session.commit();
        self.close_editor();
        self.paste.clear();
        if let Some(sheet) = &self.loaded
            && self
                .edits
                .set_cell(self.sheet as usize, r, c, &sheet.grid[r][c].text, value)
        {
            self.save_status = Some("Unsaved changes".into());
            // Predicates run over effective values: an edit can move the
            // cell in or out of the visible set (#526).
            if !self.filters.is_empty() {
                self.recompute_order();
            }
        }
        cx.notify();
        Some((r, c))
    }

    /// Cancel decision executed: the draft was never written, so restoring
    /// the pre-edit value is the absence of a write; the grid takes focus
    /// back so its bindings resume.
    fn cancel_cell_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.cell_edit.take() else {
            return;
        };
        self.discard_cell_edit(session, window, cx);
    }

    /// The write-less exit shared by Escape and the untouched raw-seed
    /// Enter (#419): no write, no dirty flag, no undo entry, cell
    /// unchanged; the grid takes focus back.
    fn discard_cell_edit(
        &mut self,
        session: omni_core::sheet_edit::CellEditSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = session.cancel();
        self.close_editor();
        self.paste.clear();
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// The raw formula-bar seed (#419): the formula text when the cell has
    /// one, else the effective value including unsaved edits.
    fn raw_value(&self, sheet: &LoadedSheet, r: usize, c: usize) -> String {
        sheet
            .formula(r, c)
            .map(str::to_owned)
            .unwrap_or_else(|| sheet.value(&self.edits, self.sheet, r, c).to_owned())
    }

    /// Move the shared session into the formula-bar slot (#419). An open
    /// session re-hosts — the same per-target input entity moves with it,
    /// so the draft and its per-cell text undo never restart; without one,
    /// the bar opens a preserved session on the active cell seeded with the
    /// raw value (formula text when present). Enter commits with the same
    /// move-down semantics as an in-cell commit.
    fn focus_formula_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing {
            return;
        }
        let Some(sheet) = self.loaded.clone() else {
            return;
        };
        let Some((r, c)) = self.selected_source() else {
            return;
        };
        let fresh = match &mut self.cell_edit {
            Some(session) => {
                session.rehost(omni_core::sheet_edit::EditHost::FormulaBar);
                false
            }
            None => true,
        };
        if fresh {
            let current = self.raw_value(&sheet, r, c);
            let mut session = omni_core::sheet_edit::CellEditSession::preserved_raw(
                self.sheet as usize,
                r,
                c,
                &current,
            );
            session.rehost(omni_core::sheet_edit::EditHost::FormulaBar);
            self.open_editor(session, window, cx);
        }
        self.edit_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Back to the grid (#419). An open session re-hosts into the cell
    /// overlay with the draft intact — commit and cancel semantics are
    /// unchanged — and the grid takes focus so its bindings resume.
    fn focus_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = &mut self.cell_edit {
            session.rehost(omni_core::sheet_edit::EditHost::Cell);
        }
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// Recompute the visual order from the live predicates and sort. The
    /// selection is stored in visual rows, so it follows its source rows to
    /// their new places; when the head's row is gone the selection falls to
    /// the row now in that slot.
    fn recompute_order(&mut self) {
        let Some(sheet) = self.loaded.clone() else {
            return;
        };
        let order = Arc::new(omni_core::sheet_edit::visible_order(
            sheet.rows as usize,
            sheet.cols as usize,
            self.header,
            &self.filters,
            self.sort,
            |r, c| sheet.value(&self.edits, self.sheet, r, c),
        ));
        let old = std::mem::replace(&mut self.order, order);
        if let Some((anchor, head)) = self.selection {
            let follow = |cell: CellRef| {
                let source = old.get((cell.0 - sheet.start.0) as usize)?;
                let visual = self.order.iter().position(|r| r == source)?;
                Some((sheet.start.0 + visual as u32, cell.1))
            };
            self.selection = match (follow(anchor), follow(head)) {
                (Some(anchor), Some(head)) => Some((anchor, head)),
                (_, moved) => moved
                    .or_else(|| self.clamp_cell(head))
                    .map(|cell| (cell, cell)),
            };
            self.drag_last = None;
        }
        self.selection_cache.take();
        self.find_cache.take();
    }

    fn refresh_order(&mut self) {
        self.recompute_order();
        self.selection = None;
        self.selection_cache.take();
        self.drag_last = None;
        self.paste.clear();
        self.scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.), px(0.)));
    }

    pub fn visible_rows(&self) -> usize {
        self.order.len()
    }

    /// The cached match list over the visible order's effective values
    /// (#530), recomputed only when the query, order or revision changed.
    fn matches(&self, sheet: &LoadedSheet, cx: &App) -> Arc<FindCache> {
        let query = self.query.read(cx).value().to_string();
        let key = FindCacheKey {
            query: query.clone(),
            revision: self.edits.revision(),
            formulas: self.formulas,
        };
        if let Some((cached, cache)) = &*self.find_cache.borrow()
            && *cached == key
        {
            return cache.clone();
        }
        let cols = sheet.cols as usize;
        let matches = omni_core::sheet_edit::find_matches(&self.order, cols, &query, |r, c| {
            self.display_value(sheet, r, c)
        });
        let cache = Arc::new(FindCache {
            set: matches.iter().copied().collect(),
            matches,
        });
        *self.find_cache.borrow_mut() = Some((key, cache.clone()));
        cache
    }

    /// Step to the next or previous find match with wrap-around in both
    /// directions (#530). Reports the position in the match count.
    fn step_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(sheet) = self.loaded.clone() else {
            return;
        };
        let cols = sheet.cols as usize;
        self.panel = Panel::Tools;
        let cache = self.matches(&sheet, cx);
        if cache.matches.is_empty() {
            self.save_status = Some("No match in visible rows".into());
            cx.notify();
            return;
        }
        let current = self
            .selection
            .map(|(_, h)| (h.0 - sheet.start.0) as usize * cols + (h.1 - sheet.start.1) as usize);
        let Some(flat) = omni_core::sheet_edit::step_match(&cache.matches, current, forward) else {
            self.save_status = Some("No match in visible rows".into());
            cx.notify();
            return;
        };
        let cell = (
            sheet.start.0 + (flat / cols) as u32,
            sheet.start.1 + (flat % cols) as u32,
        );
        self.selection = Some((cell, cell));
        self.reveal_cell(cell);
        self.save_status = None;
        cx.notify();
    }

    /// `3 of 7` while the selection sits on a hit, the bare total
    /// otherwise; `None` without a query (#530).
    fn find_count_label(&self, cx: &App) -> Option<String> {
        let sheet = self.loaded.as_ref()?;
        if self.query.read(cx).value().trim().is_empty() {
            return None;
        }
        let cache = self.matches(sheet, cx);
        let position = self.selection.and_then(|(_, head)| {
            let visual = (head.0 - sheet.start.0) as usize;
            let flat = visual * sheet.cols as usize + (head.1 - sheet.start.1) as usize;
            cache.matches.binary_search(&flat).ok()
        });
        Some(match (position, cache.matches.len()) {
            (_, 0) => "No matches".into(),
            (Some(i), total) => format!("{} of {total}", i + 1),
            (None, 1) => "1 match".into(),
            (None, total) => format!("{total} matches"),
        })
    }

    pub fn delimiter_label(&self) -> Option<&'static str> {
        Some(match self.loaded.as_ref()?.delimited.as_ref()?.delimiter {
            ';' => "Semicolon",
            '\t' => "Tab",
            _ => "Comma",
        })
    }

    /// The encoding of a delimited file that is not UTF-8.
    fn source_encoding(&self) -> Option<SourceEncoding> {
        let encoding = self.loaded.as_ref()?.delimited.as_ref()?.encoding;
        (!encoding.is_utf8()).then_some(encoding)
    }

    pub fn selection_label(&self) -> Option<String> {
        let sheet = self.loaded.as_ref()?;
        let selection = self.selection?;
        let revision = self.edits.revision();
        if let Some((cached, rev, label)) = &*self.selection_cache.borrow()
            && (*cached, *rev) == (selection, revision)
        {
            return Some(label.clone());
        }
        let (r0, r1, c0, c1) = self.selection_bounds()?;
        let at = |r: usize, c: usize| {
            address((
                sheet.start.0 + self.order[r] as u32,
                sheet.start.1 + c as u32,
            ))
        };
        let mut label = at(r0, c0);
        if r0 != r1 || c0 != c1 {
            if r0 != r1 && (self.sort.is_some() || !self.filters.is_empty()) {
                label.push_str(&format!(" … {} ({} rows)", at(r1, c1), r1 - r0 + 1));
            } else {
                label.push_str(&format!(":{}", at(r1, c1)));
            }
            let mut n = 0;
            let mut sum = 0.0;
            for &r in &self.order[r0..=r1] {
                for c in c0..=c1 {
                    let cell = &sheet.grid[r][c];
                    if let CellKind::Number(number) = cell.kind
                        && sheet.value(&self.edits, self.sheet, r, c) == cell.text
                    {
                        sum += number;
                        n += 1;
                    }
                }
            }
            if n > 0 {
                label.push_str(&format!(" · {n} numbers · Σ {}", trim_number(sum)));
            }
        }
        self.selection_cache
            .replace(Some((selection, revision, label.clone())));
        Some(label)
    }

    pub fn can_undo(&self) -> bool {
        self.edits.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.edits.can_redo()
    }

    pub fn is_dirty(&self) -> bool {
        self.shell.flow.is_saving() || self.edits.is_dirty()
    }

    /// True while the spreadsheet shows its editable grid (View|Edit toolbar
    /// segment and Save button reflect this).
    pub fn is_editing(&self) -> bool {
        self.editing
    }

    pub fn save_edits(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        let refuse = |this: &mut Self, reason: String, cx: &mut Context<Self>| {
            this.save_status = Some(reason.clone());
            cx.notify();
            gpui::Task::ready(Err(reason))
        };
        let Some(loaded) = self.loaded.clone() else {
            return refuse(
                self,
                "Sheet unavailable — wait for loading to finish".into(),
                cx,
            );
        };
        if self.shell.flow.is_saving() {
            return refuse(self, "Save already in progress".into(), cx);
        }
        // A save includes the cell being typed; its field goes away, so the
        // grid takes the keyboard back.
        if self.cell_edit.is_some() {
            let field = self.edit_input.read(cx).focus_handle(cx);
            let grid = self.shell.focus.clone();
            let _ = self.write_cell_edit(cx);
            if let Some(window) = cx.active_window() {
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, w, cx| {
                        if field.is_focused(w) {
                            w.focus(&grid, cx);
                        }
                    });
                });
            }
        }
        if !self.edits.is_dirty() {
            return gpui::Task::ready(Ok(()));
        }
        let Some(expected) = self.loaded_stamp else {
            return refuse(self, "Original file unavailable".into(), cx);
        };
        let source = self.disk_source.clone();
        let verify_path = self.path.clone();
        let snapshot = self.edits.snapshot();
        let revision = snapshot.revision();
        let sheet = self.sheet;
        let path = self.path.clone();
        let plan = SavePlan::new(
            "Save already in progress".into(),
            "Sheet changed while saving".into(),
            "Spreadsheet closed while saving".into(),
        )
        .with_reverify(Arc::new(move || {
            source_reverify(&verify_path, source.as_deref())
        }));
        self.save_status = Some("Saving…".into());
        cx.notify();
        self.shell.run_save(
            cx,
            |this| &mut this.shell,
            Some(expected),
            plan,
            move || serialize_save(&path, &loaded, &snapshot, sheet),
            move |this, _cx, result| {
                let status = match result {
                    Ok(outcome) => {
                        // This save is the baseline for the next one.
                        this.loaded_stamp = Some(outcome.stamp);
                        this.disk_source = Some(outcome.bytes.clone());
                        this.shell.load.file_size = outcome.bytes.len() as u64;
                        if this.edits.mark_saved(revision) {
                            Ok(())
                        } else {
                            Err("Earlier revision saved · newer changes remain".to_owned())
                        }
                    }
                    Err(SaveFailure::Conflict(_)) => Err(DISK_CONFLICT.to_owned()),
                    Err(failure) => Err(failure.message()),
                };
                this.save_status = Some(status.clone().err().unwrap_or_else(|| "Saved".into()));
                status
            },
        )
    }
}

const DISK_CONFLICT: &str = "Save failed: File changed on disk · export a copy instead";

/// The sheet's pre-rename check: every byte on disk must still match the
/// accepted revision, so an interior same-size edit with a preserved mtime
/// (invisible to the stamp) is refused too.
fn source_reverify(path: &Path, source: Option<&[u8]>) -> Result<(), SaveFailure> {
    if source == Some(fs::read(path).map_err(SaveFailure::io)?.as_slice()) {
        Ok(())
    } else {
        Err(SaveFailure::Conflict(DISK_CONFLICT.into()))
    }
}

/// The spreadsheet's serializer for the shared save flow: the per-format
/// lossless-only refusal rules run here — before any byte or temp file
/// exists — then the delimited text is rebuilt with the edited values.
/// Everything after the bytes (conflict guard, temp publish, rename, watch
/// re-observation) is the flow's job.
fn serialize_save(
    path: &Path,
    loaded: &LoadedSheet,
    edits: &omni_core::sheet_edit::SheetEdits,
    sheet: u32,
) -> Result<Vec<u8>, SaveFailure> {
    if let Some(reason) = loaded.refusal(path) {
        return Err(SaveFailure::refused(reason));
    }
    let data = loaded
        .delimited
        .as_ref()
        .filter(|_| sheet == 0)
        .ok_or_else(|| SaveFailure::refused("Missing source for this sheet"))?;
    let output = data
        .layout
        .serialize(&data.source, data.delimiter, &data.shape, |r, c| {
            (&loaded.grid[r][c].text, loaded.value(edits, sheet, r, c))
        });
    let encoding = data.encoding;
    // Guessed wrong, some encodings do not spell the untouched text the way
    // the file did; such a save would change what nobody edited.
    if !encoding.is_utf8() && encoding.write(&data.source).ok().as_deref() != Some(&*data.raw) {
        return Err(SaveFailure::refused(format!(
            "The file cannot be written back unchanged as {} · choose another encoding or export a UTF-8 copy",
            encoding.label()
        )));
    }
    (encoding.write(&output)).map_err(|reason| SaveFailure::refused(reason.to_string()))
}

/// One pill-worthy reason a save must be refused, in priority order. A
/// refusal is evaluated before any temp file exists, so the target stays
/// byte-identical; in-memory edits stay editable and dirty.
fn save_refusal(
    sheet_count: usize,
    path: &Path,
    container: WorkbookContainer,
    has_formulas: bool,
) -> Option<String> {
    if sheet_count > 1 {
        return Some(format!(
            "Saving would drop the other {} sheet{}",
            sheet_count - 1,
            if sheet_count == 2 { "" } else { "s" }
        ));
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(ext.as_str(), "xls" | "xlsm") {
        return Some(format!("Saving .{ext} would change the workbook format"));
    }
    match container {
        WorkbookContainer::Xlsx | WorkbookContainer::Delimited => {}
        WorkbookContainer::Xls => {
            return Some("Saving would replace this legacy .xls workbook".into());
        }
        WorkbookContainer::Xlsb => {
            return Some("Saving would replace this binary .xlsb workbook".into());
        }
        WorkbookContainer::Ods => {
            return Some("Saving would replace this OpenDocument spreadsheet".into());
        }
    }
    if has_formulas {
        return Some("Saving would replace formulas with their last results".into());
    }
    match container {
        WorkbookContainer::Delimited if matches!(ext.as_str(), "csv" | "tsv") => None,
        WorkbookContainer::Delimited => Some("Save requires a CSV or TSV destination".into()),
        _ => Some("Save cannot preserve styles, merges or objects".into()),
    }
}

/// Test driver over the shared save flow: serialize, then publish through
/// the same atomic sequence production dispatches (`SheetView::save_edits`
/// via the viewer shell).
#[cfg(test)]
fn perform_save(
    path: &Path,
    loaded: &LoadedSheet,
    edits: &SheetEdits,
    sheet: u32,
) -> Result<(), SaveFailure> {
    let bytes = serialize_save(path, loaded, edits, sheet)?;
    crate::save_flow::publish_bytes(path, bytes, Some(Stamp::read(path)), None).map(|_| ())
}

impl SheetView {
    fn first_cell(&self) -> Option<CellRef> {
        let sheet = self.loaded.as_ref()?;
        (!self.order.is_empty()).then_some(sheet.start)
    }

    fn clamp_cell(&self, cell: CellRef) -> Option<CellRef> {
        let sheet = self.loaded.as_ref()?;
        if self.order.is_empty() {
            return None;
        }
        let last_row = sheet.start.0 + self.order.len() as u32 - 1;
        let last_col = sheet.start.1 + sheet.cols - 1;
        Some((
            cell.0.clamp(sheet.start.0, last_row),
            cell.1.clamp(sheet.start.1, last_col),
        ))
    }

    fn step_cell(&self, from: Option<CellRef>, dr: i32, dc: i32) -> Option<CellRef> {
        let cell = from?;
        self.clamp_cell((
            (cell.0 as i64 + dr as i64).max(0) as u32,
            (cell.1 as i64 + dc as i64).max(0) as u32,
        ))
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let Some((r0, r1, c0, c1)) = self.selection_bounds() else {
            return;
        };
        let sheet = self.loaded.as_ref().unwrap();
        let text = selection_tsv(&self.order[r0..=r1], c0..c1 + 1, |r, c| {
            self.display_value(sheet, r, c)
        });
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn display_value<'a>(&'a self, sheet: &'a LoadedSheet, r: usize, c: usize) -> &'a str {
        if self.formulas
            && let Some(formula) = sheet.formula(r, c)
        {
            return formula;
        }
        sheet.value(&self.edits, self.sheet, r, c)
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dirty() {
            self.save_status =
                Some("Keep this sheet open until edits are saved or exported".into());
            cx.notify();
            return;
        }
        self.edits.reset();
        self.close_editor();
        self.filters = omni_core::sheet_edit::SheetFilters::new();
        self.filter_edit = None;
        self.disk_source = None;
        self.sort = None;
        self.pristine = None;
        self.order = Arc::default();
        self.selection_cache.take();
        self.panel = Panel::None;
        self.save_status = None;
        self.shell.watch.bump();
        let generation = self.shell.watch.generation();
        self.shell.load.probed = false;
        // A reload restarts the loading clock (#776): a stale one would
        // flash "Loading…" on the first frame.

        self.shell.load.error = None;
        self.selection = None;
        self.drag_last = None;
        self.loaded = None;
        self.scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.), px(0.)));

        let path = self.path.clone();
        let requested = self.sheet;
        let reading = self.reading;
        let try_preview = reading == Reading::default()
            && matches!(
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .as_deref(),
                Some("xlsx" | "xlsm")
            );
        let preview_path = path.clone();
        let preview_work = try_preview.then(|| {
            cx.background_executor()
                .spawn(async move { load_workbook_preview(&preview_path, requested) })
        });
        let work = cx
            .background_executor()
            .spawn(async move { load_as(&path, requested, reading) });

        cx.spawn_in(window, async move |weak, cx| {
            if let Some(pw) = preview_work
                && let Some(preview_outcome) = pw.await
                && let Ok((active_sheet, sheet_data)) = preview_outcome.result
            {
                let _ = weak.update_in(cx, |this, _, cx| {
                    if !this.shell.watch.fresh(generation) || this.loaded.is_some() {
                        return;
                    }
                    this.sheet = active_sheet;
                    this.col_widths = sheet_data.column_widths();
                    this.loaded = Some(sheet_data);
                    this.refresh_order();
                    this.shell.load.file_size = preview_outcome.file_size;
                    this.shell.load.error = None;
                    cx.notify();
                });
            }
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                let observed = outcome.stamp;
                this.loaded_stamp = Some(observed);
                this.shell.watch.observe(observed);
                this.shell.load.file_size = outcome.file_size;
                this.shell.load.probed = true;
                match outcome.result {
                    Ok((active_sheet, sheet_data)) => {
                        this.sheet = active_sheet;
                        // Widths reset to defaults on every reopen (#528).
                        this.col_widths = sheet_data.column_widths();
                        this.resize_drag = None;
                        this.struct_snapshots.clear();
                        this.pristine = Some(sheet_data.clone());
                        this.disk_source = sheet_data.delimited.as_ref().map(|d| d.raw.clone());
                        this.loaded = Some(sheet_data);
                        this.refresh_order();
                        this.shell.load.error = None;
                    }
                    Err(err) => {
                        this.loaded = None;
                        this.shell.load.error = Some(err.reason());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_sheet(&mut self, index: u32, window: &mut Window, cx: &mut Context<Self>) {
        if index == self.sheet || self.shell.load.error.is_some() {
            return;
        }
        if self.is_dirty() {
            self.save_status =
                Some("Undo edits before switching · export a copy first to retain them".into());
            cx.notify();
            return;
        }
        self.sheet = index;
        self.reload(window, cx);
    }

    fn on_list_visible_window(
        &mut self,
        visible_range: Range<usize>,
        bounds: Bounds<Pixels>,
        scroll_offset: Point<Pixels>,
        _item_height: Pixels,
        _item_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let x_moved = (px_f64(self.scroll_offset.x) - px_f64(scroll_offset.x)).abs() > 0.5;
        // The list reports its bounds shifted by the scroll offset; keep the
        // on-screen viewport so hit-testing counts the scroll only once.
        self.viewport_bounds = Bounds::new(bounds.origin - scroll_offset, bounds.size);
        self.scroll_offset = scroll_offset;
        if let Some((row, col)) = self.edit_target
            // A formula-bar-hosted session (#419) outlives its cell
            // leaving the viewport: only the in-cell overlay commits when
            // virtualization unmounts it.
            && self
                .cell_edit
                .as_ref()
                .is_none_or(|s| s.host() == omni_core::sheet_edit::EditHost::Cell)
        {
            let x = self.screen_x(col);
            let left =
                GUTTER_WIDTH * self.zoom_scale() + if col == 0 { 0. } else { self.pinned_w() };
            if !self
                .order
                .get(visible_range)
                .is_some_and(|rows| rows.contains(&row))
                || x + self.col_w(col) <= left
                || x >= px_f64(bounds.size.width)
            {
                // Virtualization unmounts the editor. Finish after layout,
                // and only for the input that just left the viewport.
                let input = self.edit_input.entity_id();
                cx.defer_in(window, move |this, window, cx| {
                    if this.edit_input.entity_id() == input {
                        this.commit_cell_edit(None, window, cx);
                    }
                });
            }
        }
        // Rows re-render from the fresh offset on every list layout; the sticky
        // header lives outside the list and needs one follow-up frame.
        if x_moved {
            let view = window.current_view();
            window.on_next_frame(move |_, cx| {
                cx.notify(view);
            });
        }
    }

    fn scroll_left(&self) -> f64 {
        let sheet = self.loaded.as_ref();
        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let content_w = (GUTTER_WIDTH * self.zoom_scale())
            + sheet.map_or(0.0, |s| {
                self.col_widths.total(s.cols as usize) * self.zoom_scale()
            });
        let max_scroll = (content_w - vw).max(0.0);
        (-px_f64(self.scroll_offset.x)).max(0.0).min(max_scroll)
    }

    /// The scaled width of column `j` (#528).
    fn col_w(&self, j: usize) -> f64 {
        self.col_widths.width(j) * self.zoom_scale()
    }

    /// The scaled content x where column `j` starts (after the gutter).
    fn col_x(&self, j: usize) -> f64 {
        (GUTTER_WIDTH + self.col_widths.x_before(j)) * self.zoom_scale()
    }

    /// The scaled width of the pinned leading column (#533), zero when
    /// nothing is pinned: a single-column sheet has nothing to pan past,
    /// and a column wider than 60% of the viewport would starve the rest.
    fn pinned_w(&self) -> f64 {
        let Some(sheet) = &self.loaded else {
            return 0.0;
        };
        let vw = px_f64(self.viewport_bounds.size.width);
        let lead = GUTTER_WIDTH * self.zoom_scale() + self.col_w(0);
        if sheet.cols > 1 && (vw <= 1.0 || lead <= vw * 0.6) {
            self.col_w(0)
        } else {
            0.0
        }
    }

    /// Where column `j` starts on screen, relative to the viewport's left.
    fn screen_x(&self, j: usize) -> f64 {
        if j == 0 && self.pinned_w() > 0.0 {
            self.col_x(0)
        } else {
            self.col_x(j) - self.scroll_left()
        }
    }

    /// The columns to draw, in paint order: the scrolled window first, then
    /// the pinned leading column on top of it (#533).
    fn painted_columns(&self) -> Vec<usize> {
        let pinned = self.pinned_w() > 0.0;
        let mut columns: Vec<usize> = self
            .column_window()
            .filter(|&j| !(pinned && j == 0))
            .collect();
        if pinned {
            columns.push(0);
        }
        columns
    }

    /// Autofit column `j` to its longest value (#528), bounded by the
    /// shared minimum and maximum widths.
    fn autofit_column(&mut self, j: usize, cx: &mut Context<Self>) {
        let Some(sheet) = &self.loaded else {
            return;
        };
        let longest = (0..sheet.rows as usize)
            .map(|r| self.display_value(sheet, r, j).chars().count())
            .max()
            .unwrap_or(0);
        self.col_widths.resize(j, text_width(longest));
        cx.notify();
    }

    /// Visible column range in used-range indices, padded with a small
    /// margin. Per-column widths drive the window (#528).
    fn column_window(&self) -> Range<usize> {
        let Some(sheet) = self.loaded.as_ref() else {
            return 0..0;
        };
        let cols = sheet.cols as usize;
        let vw = px_f64(self.viewport_bounds.size.width);
        if vw <= 1.0 {
            return 0..cols.min(32);
        }
        let z = self.zoom_scale();
        let left = (self.scroll_left() / z - GUTTER_WIDTH).max(0.0);
        let right = (self.scroll_left() + vw) / z - GUTTER_WIDTH;
        let first = self.col_widths.col_at(left, cols).unwrap_or(cols);
        let last = self.col_widths.col_at(right, cols).map_or(cols, |c| c + 1);
        if first >= last {
            return 0..0;
        }
        first.saturating_sub(COL_WINDOW_MARGIN)..(last + COL_WINDOW_MARGIN).min(cols)
    }

    fn reveal_cell(&mut self, cell: CellRef) {
        let Some(sheet) = self.loaded.as_ref() else {
            return;
        };
        let rel_row = cell.0.saturating_sub(sheet.start.0) as usize;
        self.scroll.scroll_to_item(rel_row, ScrollStrategy::Top);

        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let j = cell.1.saturating_sub(sheet.start.1) as usize;
        let left = self.col_x(j);
        let right = left + self.col_w(j);
        let scroll = self.scroll_left();
        // The gutter and the pinned column cover the viewport's left edge.
        let pinned = self.pinned_w();
        let lead = GUTTER_WIDTH * self.zoom_scale() + pinned;
        if j == 0 && pinned > 0.0 {
            return;
        }
        if left < scroll + lead || right > scroll + vw {
            let target = if left < scroll + lead {
                (left - lead).max(0.0)
            } else {
                (right - vw).max(0.0)
            };
            let content_w = (GUTTER_WIDTH * self.zoom_scale())
                + self.col_widths.total(sheet.cols as usize) * self.zoom_scale();
            let max_scroll = (content_w - vw).max(0.0);
            let y = self.scroll.0.borrow().base_handle.offset().y;
            self.scroll
                .0
                .borrow()
                .base_handle
                .set_offset(point(px(-(target.min(max_scroll)) as f32), y));
        }
    }

    fn cell_at(&self, position: Point<Pixels>) -> Option<CellRef> {
        let sheet = self.loaded.as_ref()?;
        if sheet.is_empty() || self.shell.load.error.is_some() {
            return None;
        }
        let x = px_f64(position.x - self.viewport_bounds.origin.x);
        let y = px_f64(position.y - self.viewport_bounds.origin.y);
        if x < (GUTTER_WIDTH * self.zoom_scale())
            || y < 0.0
            || y >= px_f64(self.viewport_bounds.size.height)
            || x >= px_f64(self.viewport_bounds.size.width)
        {
            return None;
        }
        let scroll_top = (-px_f64(self.scroll_offset.y)).max(0.0);
        let row = ((y + scroll_top) / (ROW_HEIGHT * self.zoom_scale())).floor();
        if row < 0.0 || row >= self.order.len() as f64 {
            return None;
        }
        // Content x minus the leading gutter offset; clicks on the sticky
        // gutter itself select nothing. The pinned column does not scroll.
        let gutter = GUTTER_WIDTH * self.zoom_scale();
        let scroll = if x < gutter + self.pinned_w() {
            0.0
        } else {
            self.scroll_left()
        };
        let gx = x + scroll - gutter;
        let Some(col) = self.col_widths.col_at(gx, sheet.cols as usize) else {
            return None;
        };
        Some((sheet.start.0 + row as u32, sheet.start.1 + col as u32))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut cell) = self.cell_at(event.position) else {
            return;
        };
        // A click on another cell while an edit is open commits it instead
        // of discarding the text: commit-then-select, never refocus while
        // the edit is still open (#417).
        if self.cell_edit.is_some() {
            let base = self.loaded.as_ref().map_or(0, |s| s.start.0);
            let clicked = self.order.get((cell.0 - base) as usize).copied();
            self.commit_cell_edit(None, window, cx);
            // Under filters the commit can move the clicked row.
            let Some(visual) = self.order.iter().position(|&r| Some(r) == clicked) else {
                return;
            };
            cell.0 = base + visual as u32;
        }
        window.focus(&self.shell.focus, cx);
        if event.modifiers.shift
            && let Some((anchor, _)) = self.selection
        {
            self.selection = Some((anchor, cell));
        } else {
            self.selection = Some((cell, cell));
        }
        if self.editing
            && event.click_count == 2
            && !event.modifiers.shift
            && let Some((r, c)) = self.selected_source()
            && let Some(sheet) = &self.loaded
        {
            let current = sheet.value(&self.edits, self.sheet, r, c);
            let session = omni_core::sheet_edit::CellEditSession::preserved(
                self.sheet as usize,
                r,
                c,
                current,
            );
            self.drag_last = None;
            // Suppress the surface's automatic mouse-down focus transfer
            // so the input keeps the focus assigned by open_editor.
            window.prevent_default();
            self.open_editor(session, window, cx);
        } else {
            self.drag_last = Some(cell);
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        // An active header-border drag resizes that column (#528).
        if let Some((col, start_x, start_w)) = self.resize_drag {
            let dx = px_f64(event.position.x) - start_x;
            let width = start_w + dx / self.zoom_scale();
            self.col_widths.resize(col, width);
            cx.notify();
            return;
        }
        let Some(drag_start) = self.drag_last else {
            return;
        };
        if !event.dragging() {
            self.drag_last = None;
            return;
        }
        let Some(cell) = self.cell_at(event.position) else {
            return;
        };
        if cell == drag_start {
            return;
        }
        if let Some((anchor, _)) = self.selection {
            self.selection = Some((anchor, cell));
            self.drag_last = Some(cell);
            cx.notify();
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.drag_last = None;
        if self.resize_drag.take().is_some() {
            cx.notify();
        }
    }

    fn selection_bounds(&self) -> Option<(usize, usize, usize, usize)> {
        let sheet = self.loaded.as_ref()?;
        let (anchor, head) = self.selection?;
        let rel = |value: u32, base: u32| value.saturating_sub(base) as usize;
        Some((
            rel(anchor.0.min(head.0), sheet.start.0),
            rel(anchor.0.max(head.0), sheet.start.0),
            rel(anchor.1.min(head.1), sheet.start.1),
            rel(anchor.1.max(head.1), sheet.start.1),
        ))
    }

    /// The shared session input's host wrapper (#419): the same key
    /// context and Run interception in both the cell overlay and the
    /// formula-bar slot, so Enter/Tab commit-and-move and Escape cancels
    /// from either surface.
    fn editor_host(&self, id: &'static str, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        use crate::viewer_commands::{SheetCommand, ViewerCommand};
        div()
            .id(id)
            .debug_selector(|| id.to_owned())
            .key_context(crate::command_registry::KEY_CTX_SHEET_EDIT_PRIMARY)
            // A caret click must never bubble into commit-then-select.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(
                cx.listener(|this, action: &crate::commands::Run, window, cx| {
                    if let Command::Viewer(ViewerCommand::Sheet(
                        cmd @ (SheetCommand::CommitCellEditDown
                        | SheetCommand::CommitCellEditRight
                        | SheetCommand::CancelCellEdit),
                    )) = action.command
                    {
                        this.apply_sheet_command(cmd, window, cx);
                        cx.stop_propagation();
                    } else {
                        cx.propagate();
                    }
                }),
            )
    }

    fn cell_editor(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        self.editor_host("sheet-cell-editor", cx).size_full().child(
            gpui_component::input::Input::new(&self.edit_input)
                .aria_label("Cell editor")
                .appearance(false)
                .h_full()
                .py_0()
                .px_1()
                .text_size(px(13. * self.zoom_scale() as f32)),
        )
    }

    /// The formula-bar slot (#419), the session's second host. When the
    /// session hosts here it carries the live shared input; otherwise the
    /// slot mirrors the draft (in-cell host) or the raw value of the active
    /// cell (no session), and a click moves the session here without
    /// losing the draft.
    fn formula_bar(
        &self,
        r: usize,
        c: usize,
        sheet: &LoadedSheet,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let hosting = self
            .cell_edit
            .as_ref()
            .is_some_and(|s| s.host() == omni_core::sheet_edit::EditHost::FormulaBar);
        let slot: gpui::AnyElement = if hosting {
            self.editor_host("sheet-formula-input", cx)
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    gpui_component::input::Input::new(&self.edit_input)
                        .aria_label("Formula bar")
                        .appearance(false)
                        .h_full(),
                )
                .into_any_element()
        } else {
            // Mirror, not a second editor: the draft or raw value renders
            // as plain text so the two surfaces can never diverge.
            let text = match self.cell_edit.as_ref() {
                Some(session) => session.draft().to_owned(),
                None => self.raw_value(sheet, r, c),
            };
            div()
                .min_w_0()
                .flex_1()
                .truncate()
                .child(text)
                .into_any_element()
        };
        div()
            .id("sheet-formula-bar")
            .debug_selector(|| "sheet-formula-bar".into())
            // The selected cell: its address is the name, its content the
            // value.
            .role(Role::Group)
            .aria_label(format!(
                "Cell {}",
                address((sheet.start.0 + r as u32, sheet.start.1 + c as u32))
            ))
            .aria_value(self.raw_value(sheet, r, c))
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .flex_shrink_0()
            .min_w_0()
            .px_1()
            .py_1()
            .h(px(28.))
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(px(12.))
            .overflow_x_scroll()
            .whitespace_nowrap()
            // Click-to-focus (#419): the session moves here without losing
            // the draft, and the input keeps the focus — the surface's
            // automatic mouse-down focus transfer must not take it back
            // (the #418 double-click suppresses it for the same reason).
            // The mounted input swallows its own caret clicks.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    this.focus_formula_bar(window, cx);
                }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(cx.theme().muted_foreground)
                    .child(address((
                        sheet.start.0 + r as u32,
                        sheet.start.1 + c as u32,
                    ))),
            )
            .child(slot)
    }

    fn render_sheet_row(&self, rel_row: usize, cx: &mut Context<Self>) -> AnyElement {
        let sheet = self.loaded.as_ref().expect("rows render only when loaded");
        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let content_w = (GUTTER_WIDTH * self.zoom_scale())
            + self.col_widths.total(sheet.cols as usize) * self.zoom_scale();
        let row_w = vw.max(content_w);
        let scroll_left = self.scroll_left();
        let border = cx.theme().border;

        let mut row = div()
            .relative()
            .text_size(px(13. * self.zoom_scale() as f32))
            .w(px(row_w as f32))
            .h(px((ROW_HEIGHT * self.zoom_scale()) as f32))
            .flex_shrink_0();

        let pinned = self.pinned_w() > 0.0;
        for j in self.painted_columns() {
            let source_row = self.order[rel_row];
            let cell = &sheet.grid[source_row][j];
            let value = self.display_value(sheet, source_row, j);
            let mut cell_el = div()
                .absolute()
                .left(px((scroll_left + self.screen_x(j)) as f32))
                .top_0()
                .w(px(self.col_w(j) as f32))
                .h(px((ROW_HEIGHT * self.zoom_scale()) as f32))
                .flex()
                .items_center()
                .px_1()
                .overflow_hidden()
                .border_r_1()
                .border_b_1()
                .border_color(border);
            if cell.numeric {
                cell_el = cell_el.justify_end();
            }
            // Every hit highlights while the find field is showing (#530).
            let hit = self.panel == Panel::Tools
                && self.find_cache.borrow().as_ref().is_some_and(|(_, cache)| {
                    cache.set.contains(&(rel_row * sheet.cols as usize + j))
                });
            let tint = cx.theme().accent.opacity(0.22);
            if pinned && j == 0 {
                // Opaque, so scrolled cells pass underneath.
                let base = cx.theme().background;
                cell_el = cell_el.bg(if hit { base.blend(tint) } else { base });
            } else if hit {
                cell_el = cell_el.bg(tint);
            }
            // Host the single focused input in the source cell's normal
            // paint layer so zoom, resizing and pinned columns apply to it
            // — but only while the session hosts in-cell (#419); a
            // formula-bar-hosted session mirrors its draft here instead.
            let overlay = self.edit_target == Some((source_row, j));
            if overlay
                && self
                    .cell_edit
                    .as_ref()
                    .is_none_or(|s| s.host() == omni_core::sheet_edit::EditHost::Cell)
            {
                cell_el = cell_el
                    .p_0()
                    .bg(cx.theme().background)
                    .child(self.cell_editor(cx));
            } else if overlay {
                if let Some(session) = &self.cell_edit {
                    cell_el = cell_el.child(session.draft().to_owned());
                }
            } else if !value.is_empty() {
                cell_el = cell_el.child(value.to_owned());
            }
            // The selection outline paints with its own layer: scrolled
            // cells sit under the pinned column, so does their outline.
            if pinned && j == 0 {
                row = row.children(self.selection_outline(rel_row, 1, usize::MAX, cx));
                row = row.child(cell_el);
                row = row.children(self.selection_outline(rel_row, 0, 0, cx));
            } else {
                row = row.child(cell_el);
            }
        }
        if !pinned {
            row = row.children(self.selection_outline(rel_row, 0, usize::MAX, cx));
        }

        // Sticky row-number gutter pinned to the viewport's left edge.
        let number = sheet.start.0 + self.order[rel_row] as u32 + 1;
        row = row.child(
            div()
                .absolute()
                .left(px(scroll_left as f32))
                .top_0()
                .w(px((GUTTER_WIDTH * self.zoom_scale()) as f32))
                .h(px((ROW_HEIGHT * self.zoom_scale()) as f32))
                .flex()
                .items_center()
                .justify_end()
                .px_1()
                .bg(cx.theme().muted)
                .border_r_1()
                .border_b_1()
                .border_color(border)
                .text_size(px(11. * self.zoom_scale() as f32))
                .text_color(cx.theme().muted_foreground)
                .child(number.to_string()),
        );

        row.into_any_element()
    }

    /// Selection segment: 1px accent border around the selected rectangle,
    /// drawn per visible row, limited to columns `from..=to`.
    fn selection_outline(
        &self,
        rel_row: usize,
        from: usize,
        to: usize,
        cx: &App,
    ) -> Option<gpui::Div> {
        let (r0, r1, c0, c1) = self.selection_bounds()?;
        let (c0, c1) = (c0.max(from), c1.min(to));
        if rel_row < r0 || rel_row > r1 || c0 > c1 {
            return None;
        }
        let w = self.col_widths.span(c0..=c1) * self.zoom_scale();
        Some(
            div()
                .absolute()
                .left(px((self.scroll_left() + self.screen_x(c0)) as f32))
                .top_0()
                .w(px(w as f32))
                .h(px((ROW_HEIGHT * self.zoom_scale()) as f32))
                .border_1()
                .border_color(cx.theme().accent),
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let mut header = div()
            .flex_shrink_0()
            .relative()
            .h(px((HEADER_HEIGHT * self.zoom_scale()) as f32))
            .w_full()
            .overflow_hidden()
            .bg(cx.theme().muted);
        for j in self.painted_columns() {
            let Some(sheet) = self.loaded.as_ref() else {
                break;
            };
            let mut label = column_label(sheet.start.1 + j as u32);
            if self.header && sheet.rows > 0 {
                label.push_str(" · ");
                label.extend(sheet.value(&self.edits, self.sheet, 0, j).chars().take(48));
            }
            // Header-click sort (#525): the direction decision is the pure
            // `header_sort_toggle` — new column ascending, same column
            // reversed — applied to the live sort selection.
            let sorted = self.sort.is_some_and(|(c, _)| c == j);
            header = header.child(
                div()
                    .id(("sheet-header-cell", j))
                    .role(Role::Button)
                    .aria_label(format!("Column {label}"))
                    .aria_selected(sorted)
                    .absolute()
                    .left(px(self.screen_x(j) as f32))
                    .bg(cx.theme().muted)
                    .top_0()
                    .w(px(self.col_w(j) as f32))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px((11. * self.zoom_scale()) as f32))
                    .when(sorted, |el| {
                        el.text_color(cx.theme().accent)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .when(!sorted, |el| el.text_color(cx.theme().muted_foreground))
                    .border_r_1()
                    .border_b_1()
                    .border_color(border)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(label)
                    .on_press(cx.listener(move |this, _, _, cx| {
                        this.sort = omni_core::sheet_edit::header_sort_toggle(this.sort, j);
                        this.refresh_order();
                        cx.notify();
                    }))
                    // The border drag handle (#528): press starts a drag
                    // resize, double-press autofits. Stopping propagation
                    // keeps the header's sort click quiet.
                    .child(
                        div()
                            .id(("sheet-col-resize", j))
                            .absolute()
                            .right_0()
                            .top_0()
                            .h_full()
                            .w(px(6.))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    if event.click_count >= 2 {
                                        this.resize_drag = None;
                                        this.autofit_column(j, cx);
                                    } else {
                                        this.resize_drag = Some((
                                            j,
                                            px_f64(event.position.x),
                                            this.col_widths.width(j),
                                        ));
                                    }
                                    cx.stop_propagation();
                                }),
                            ),
                    ),
            );
        }
        // Sticky corner over the scrolling labels.
        header = header.child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .w(px((GUTTER_WIDTH * self.zoom_scale()) as f32))
                .h_full()
                .bg(cx.theme().muted)
                .border_r_1()
                .border_b_1()
                .border_color(border),
        );
        header.into_any_element()
    }

    fn render_sheet_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(sheet) = self.loaded.as_ref() else {
            return div().h(px(STRIP_HEIGHT as f32)).into_any_element();
        };
        let mut strip = div()
            .id("sheet-tab-strip")
            .role(Role::TabList)
            .flex_shrink_0()
            .h(px(STRIP_HEIGHT as f32))
            .w_full()
            .flex()
            .overflow_x_scroll()
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border);
        for (index, tab_name) in sheet.sheet_names.iter().enumerate() {
            let active = index == self.sheet as usize;
            let name_label = if sheet.inventory.hidden.contains(tab_name) {
                format!("{tab_name} (hidden)")
            } else {
                tab_name.clone()
            };
            strip = strip.child(
                div()
                    .id(("sheet-tab", index))
                    .role(Role::Tab)
                    .aria_label(name_label.clone())
                    .aria_selected(active)
                    .aria_position_in_set(index + 1)
                    .h_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .text_size(px(12.))
                    .when(active, |el| {
                        el.bg(cx.theme().background)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .border_b_2()
                            .border_color(cx.theme().border)
                    })
                    .when(!active, |el| el.text_color(cx.theme().muted_foreground))
                    .child(name_label)
                    .on_press(cx.listener(move |this, _, window, cx| {
                        this.select_sheet(index as u32, window, cx);
                    })),
            );
        }
        strip.into_any_element()
    }
}

impl TabCapabilities for gpui::Entity<SheetView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        Some(self)
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        self.read(cx).offers_command(command)
    }

    fn unavailable(&self, command: &crate::commands::Command, cx: &gpui::App) -> Option<String> {
        let crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Sheet(command)) =
            command
        else {
            return None;
        };
        self.read(cx).structural_reason(*command)
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary()
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        summary: &TabSummary,
        info: &mut TabFooterInfo,
        cx: &gpui::App,
    ) -> Option<String> {
        let sheet = self.read(cx);
        if let Some(delimiter) = sheet.delimiter_label() {
            info.prepend(delimiter);
        }
        if let Some(encoding) = sheet.source_encoding() {
            info.prepend(encoding.label());
        }
        if let TabSummary::Sheet {
            rows: Some(rows), ..
        } = summary
            && sheet.visible_rows() != *rows as usize
        {
            info.prepend(&format!("{} visible", sheet.visible_rows()));
        }
        if let Some(address) = sheet.selection_label() {
            info.prepend(&address);
        }
        sheet.footer_error().map(str::to_owned)
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(self.read(cx).resource())
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, path: std::path::PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |view, cx| view.set_path(path, window, cx));
    }

    fn toolbar(&self, cx: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        let view = self.read(cx);
        let editing = view.is_editing();
        Some(crate::toolbar::ToolbarLive {
            shown: view.shell.load.error.is_none(),
            editing,
            can_undo: view.can_undo(),
            can_redo: view.can_redo(),
            view: editing.into(),
            ..crate::toolbar::ToolbarLive::new(&crate::toolbar::sheet::DECL)
        })
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl ViewerVerbs for gpui::Entity<SheetView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, gesture: ZoomGesture) -> Option<crate::viewer_commands::ViewerCommand> {
        use crate::viewer_commands::{SheetCommand, ViewerCommand};
        Some(ViewerCommand::Sheet(match gesture {
            ZoomGesture::Magnify(factor) => SheetCommand::ZoomBy(factor),
            ZoomGesture::SmartMagnify => SheetCommand::ZoomActual,
        }))
    }

    fn dispatch(
        &self,
        command: crate::viewer_commands::ViewerCommand,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        let crate::viewer_commands::ViewerCommand::Sheet(command) = command else {
            return false;
        };
        self.update(cx, |view, cx| view.apply_sheet_command(command, window, cx));
        true
    }
}

impl TabEdits for gpui::Entity<SheetView> {
    fn is_dirty(&self, cx: &gpui::App) -> bool {
        let view = self.read(cx);
        // A cell still being typed is as unsaved as a committed one.
        view.is_dirty()
            || view
                .cell_edit
                .as_ref()
                .is_some_and(omni_core::sheet_edit::CellEditSession::is_changed)
    }

    fn save_edits(&self, cx: &mut gpui::App) -> gpui::Task<Result<(), String>> {
        self.update(cx, |view, cx| view.save_edits(cx))
    }
}

impl Focusable for SheetView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

/// Cache key for the find-match list (#530). Order rebuilds drop the
/// cache outright, so only the value inputs are keyed here.
#[derive(Clone, PartialEq, Eq)]
struct FindCacheKey {
    query: String,
    revision: u64,
    formulas: bool,
}

/// The flat match indices plus a set for highlight rendering (#530).
struct FindCache {
    matches: Vec<usize>,
    set: std::collections::HashSet<usize>,
}

#[derive(Clone, Copy)]
enum SheetAction {
    Panel(Panel),
    /// Cycle the filter composer's comparison operator (#526).
    FilterOp,
    /// Add a predicate on the selected column from the operand input (#526).
    AddFilter,
    /// Load the chip's predicate into the composer (#526).
    EditFilter(usize),
    /// Remove the chip's predicate (#526).
    RemoveFilter(usize),
    Reset,
    Find,
    FindPrev,
    Sort(bool),
    Header,
    Profile,
    Formula,
    Delimiter,
    Encoding,
    Undo,
    Redo,
    Paste,
    ConfirmPaste,
    CancelPaste,
    DiscardCopy,
    Scope,
    Format,
    Nulls,
    Keys,
    Types,
    Export,
    Orientation,
    Fit,
}

fn visible_text(text: &str) -> String {
    text.replace('\t', " ⇥ ")
        .replace('\r', "␍")
        .replace('\n', "↵")
}

impl SheetView {
    fn run_action(&mut self, action: SheetAction, window: &mut Window, cx: &mut Context<Self>) {
        use SheetAction as A;
        let Some(sheet) = self.loaded.clone() else {
            return;
        };
        let (_, col) = self.selected_source().unwrap_or_default();
        match action {
            A::Panel(p) => self.panel = if self.panel == p { Panel::None } else { p },
            A::Header | A::Reset | A::Sort(_) => {
                match action {
                    A::Header => self.header = !self.header,
                    A::Reset => {
                        self.filters = omni_core::sheet_edit::SheetFilters::new();
                        self.filter_edit = None;
                        self.sort = None;
                    }
                    A::Sort(desc) => self.sort = Some((col, desc)),
                    _ => unreachable!(),
                }
                if !matches!(action, A::Header) || self.sort.is_some() || !self.filters.is_empty() {
                    self.refresh_order();
                }
            }
            A::FilterOp => {
                use omni_core::sheet_edit::FilterOp as F;
                self.filter_op = match self.filter_op {
                    F::Gt => F::Ge,
                    F::Ge => F::Lt,
                    F::Lt => F::Le,
                    F::Le => F::Eq,
                    F::Eq => F::Gt,
                };
            }
            A::AddFilter => {
                let operand = self.filter_input.read(cx).value().trim().to_owned();
                if operand.is_empty() {
                    self.save_status = Some("Type a filter operand first".into());
                } else {
                    let editing = self.filter_edit.take();
                    let col = editing
                        .and_then(|i| self.filters.predicates().get(i))
                        .map_or(col, |f| f.col);
                    let filter = omni_core::sheet_edit::SheetFilter {
                        col,
                        op: self.filter_op,
                        operand,
                    };
                    match editing {
                        Some(index) => self.filters.replace(index, filter),
                        None => self.filters.add(filter),
                    }
                    self.refresh_order();
                }
            }
            A::EditFilter(index) => {
                if let Some(filter) = self.filters.predicates().get(index).cloned() {
                    self.panel = Panel::Tools;
                    self.filter_op = filter.op;
                    self.filter_edit = Some(index);
                    self.filter_input
                        .update(cx, |input, cx| input.set_text(filter.operand, window, cx));
                }
            }
            A::RemoveFilter(index) => {
                self.filters.remove(index);
                self.filter_edit = None;
                self.refresh_order();
            }
            A::Find => self.step_find(true, cx),
            A::FindPrev => self.step_find(false, cx),
            A::Profile => {
                let mut empty = 0;
                let mut numeric = 0;
                let mut longest = 0;
                for &r in &*self.order {
                    if self.header && r == 0 {
                        continue;
                    }
                    let value = sheet.value(&self.edits, self.sheet, r, col);
                    empty += usize::from(value.is_empty());
                    numeric += usize::from(
                        matches!(sheet.grid[r][col].kind, CellKind::Number(_))
                            && value == sheet.grid[r][col].text,
                    );
                    longest = longest.max(value.chars().count());
                }
                self.save_status = Some(format!(
                    "Column {} · {empty} empty · {numeric} numeric · up to {longest} characters",
                    column_label(sheet.start.1 + col as u32)
                ));
            }
            A::Formula => {
                self.formulas = !self.formulas;
                self.save_status =
                    (self.formulas && sheet.inventory.formulas.is_empty()).then(|| {
                        if sheet.has_formulas {
                            "Formula scan unavailable".into()
                        } else {
                            "No formulas detected".into()
                        }
                    });
            }
            A::Delimiter => {
                if self.is_dirty() {
                    self.save_status = Some("Finish edits before changing delimiter".into());
                } else {
                    self.reading.delimiter = match self.reading.delimiter {
                        None => Some(','),
                        Some(',') => Some(';'),
                        Some(';') => Some('\t'),
                        _ => None,
                    };
                    self.reload(window, cx);
                }
            }
            A::Encoding => {
                if self.is_dirty() {
                    self.save_status = Some("Finish edits before changing encoding".into());
                } else if let Some(current) = self.source_encoding() {
                    let choices = SourceEncoding::CHOICES;
                    let at = choices.iter().position(|e| *e == current.encoding());
                    self.reading.encoding =
                        Some(choices[at.map_or(0, |at| (at + 1) % choices.len())]);
                    self.reload(window, cx);
                }
            }
            A::DiscardCopy => {
                if self.exported_revision == Some(self.edits.revision())
                    && sheet.refusal(&self.path).is_some()
                {
                    self.edits.reset();
                    self.struct_snapshots.clear();
                    if let Some(pristine) = self.pristine.clone()
                        && !Arc::ptr_eq(&pristine, &sheet)
                    {
                        // Column-bound view state followed the discarded
                        // structure; start it over with the original one.
                        self.col_widths = pristine.column_widths();
                        self.filters = omni_core::sheet_edit::SheetFilters::new();
                        self.filter_edit = None;
                        self.sort = None;
                        self.loaded = Some(pristine);
                    }
                    self.close_editor();
                    self.editing = false;
                    self.refresh_order();
                    self.save_status = Some("Returned to original values".into());
                }
            }
            A::Undo | A::Redo => {
                let undo = matches!(action, A::Undo);
                let outcome = if undo {
                    self.edits.undo()
                } else {
                    self.edits.redo()
                };
                // A structural step asks the host to mirror the change on
                // its grid (#529): undo applies the inverse, redo the op
                // forward.
                match outcome {
                    Some(omni_core::sheet_edit::EditOutcome::Structure { op, .. }) => {
                        self.mirror_structure(op, undo);
                    }
                    Some(_) if !self.filters.is_empty() => self.recompute_order(),
                    _ => {}
                }
                self.close_editor();
                self.paste.clear();
                self.save_status = None;
            }
            A::Paste => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                match omni_core::csv::parse_with_delimiter(&text, MAX_SHEET_CELLS, Some('\t')) {
                    omni_core::csv::CsvParse::Table(table)
                        if !table.rows.is_empty() && table.layout.malformed == 0 =>
                    {
                        self.paste = table.rows;
                        self.save_status = None;
                    }
                    _ => {
                        self.save_status =
                            Some("Expected valid clipboard TSV within the sheet limit".into())
                    }
                }
            }
            A::CancelPaste => self.paste.clear(),
            A::ConfirmPaste => {
                let start = self
                    .selection
                    .map_or(0, |(_, h)| (h.0 - sheet.start.0) as usize);
                if start + self.paste.len() > self.order.len()
                    || self
                        .paste
                        .iter()
                        .any(|r| col + r.len() > sheet.cols as usize)
                {
                    self.save_status = Some("Paste would extend outside the visible grid".into());
                } else {
                    // The whole block folds into one undo entry (#527): a
                    // single ⌘Z restores the pre-paste state.
                    self.edits.begin_batch();
                    for (i, row) in std::mem::take(&mut self.paste).into_iter().enumerate() {
                        let r = self.order[start + i];
                        for (j, text) in row.into_iter().enumerate() {
                            self.edits.set_cell(
                                self.sheet as usize,
                                r,
                                col + j,
                                &sheet.grid[r][col + j].text,
                                text,
                            );
                        }
                    }
                    self.edits.commit_batch();
                    if !self.filters.is_empty() {
                        self.recompute_order();
                    }
                    self.close_editor();
                    self.save_status = None;
                }
            }
            A::Scope => {
                self.export.scope = match self.export.scope {
                    Scope::Selection => Scope::Visible,
                    Scope::Visible => Scope::Sheet,
                    Scope::Sheet if sheet.sheet_names.len() > 1 => Scope::Workbook,
                    _ => Scope::Selection,
                }
            }
            A::Format => {
                self.export.format = match self.export.format {
                    Format::Csv => Format::Tsv,
                    Format::Tsv => Format::Json,
                    Format::Json => Format::Jsonl,
                    Format::Jsonl => Format::Markdown,
                    Format::Markdown => Format::Html,
                    Format::Html => Format::Xlsx,
                    Format::Xlsx => Format::Ods,
                    Format::Ods => Format::Pdf,
                    Format::Pdf => Format::Csv,
                }
            }
            A::Nulls => self.export.nulls = !self.export.nulls,
            A::Keys => self.export.letters = !self.export.letters,
            A::Types => self.export.all_text = !self.export.all_text,
            A::Orientation => {
                self.export.orientation = match self.export.orientation {
                    Orientation::Auto => Orientation::Portrait,
                    Orientation::Portrait => Orientation::Landscape,
                    Orientation::Landscape => Orientation::Auto,
                }
            }
            A::Fit => self.export.split_columns = !self.export.split_columns,
            A::Export => {
                if let Some(job_id) = self.shell.load.exporting {
                    crate::jobs::JobManager::global(cx)
                        .update(cx, |jobs, cx| jobs.cancel(job_id, cx));
                } else {
                    self.export_copy(cx);
                }
            }
        }
        cx.notify();
    }

    fn controls(&self, cx: &mut Context<Self>) -> AnyElement {
        use SheetAction as A;
        let Some(sheet) = self.loaded.as_ref() else {
            return div().children(self.save_status.clone()).into_any_element();
        };
        // Built before the `button` helper captures `cx` (#419).
        let formula_bar = if self.editing {
            self.edit_target
                .or_else(|| self.selected_source())
                .map(|(r, c)| self.formula_bar(r, c, sheet, cx).into_any_element())
        } else {
            None
        };
        let button = |id: &'static str, label: String, action: A| {
            crate::ui::labeled_button(id, gpui_component::Size::XSmall)
                .label(label)
                .on_press(cx.listener(move |this, _, w, cx| this.run_action(action, w, cx)))
        };
        let bar = |id: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .py_1()
                .w_full()
                .flex_shrink_0()
                .overflow_x_scroll()
                .whitespace_nowrap()
                .text_size(px(12.))
        };
        let mut surface = div().flex().flex_col().flex_shrink_0().w_full();
        if let Some(reason) = sheet.refusal(&self.path) {
            let mode = if self.editing {
                "Editing values copy · export only"
            } else {
                "Export only"
            };
            surface = surface
                .child(bar("sheet-readonly").child(gpui::text!(format!("{mode} · {reason}"))));
        }
        let mut main = bar("sheet-tools").child(button(
            "sheet-record",
            "Record".into(),
            A::Panel(Panel::Record),
        ));
        if sheet.delimited.is_some() {
            main = main.child(button(
                "sheet-source",
                "Source".into(),
                A::Panel(Panel::Source),
            ));
        } else if !self.editing {
            main = main.child(button(
                "sheet-formulas",
                if self.formulas {
                    "Show values"
                } else {
                    "Show formulas"
                }
                .into(),
                A::Formula,
            ));
        }
        if self.is_dirty()
            && self.exported_revision == Some(self.edits.revision())
            && sheet.refusal(&self.path).is_some()
        {
            main = main.child(button(
                "sheet-discard-copy",
                "Discard exported edits".into(),
                A::DiscardCopy,
            ));
        }
        if self.sort.is_some() || !self.filters.is_empty() {
            main = main.child(button(
                "sheet-reset-order",
                format!("Reset · {} / {} rows", self.order.len(), sheet.rows),
                A::Reset,
            ));
        }
        surface = surface.child(main);
        // Filter chips (#526): every active predicate is a removable chip
        // so the filtering columns stay visible at a glance.
        if !self.filters.is_empty() {
            let label = |col: usize| column_label(sheet.start.1 + col as u32);
            let mut chips = bar("sheet-filter-chips");
            for (i, f) in self.filters.predicates().iter().enumerate() {
                chips = chips.child(
                    div()
                        .id(("sheet-filter-chip", i))
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .rounded_sm()
                        .bg(cx.theme().muted)
                        .text_size(px(11.))
                        .child(
                            button(
                                "sheet-filter-chip-edit",
                                f.chip_label(label),
                                A::EditFilter(i),
                            )
                            .accessibility_label(format!("Edit filter {}", f.chip_label(label))),
                        )
                        .child(
                            button("sheet-filter-chip-remove", "×".into(), A::RemoveFilter(i))
                                .accessibility_label(format!(
                                    "Remove filter {}",
                                    f.chip_label(label)
                                )),
                        ),
                );
            }
            surface = surface.child(chips);
        }
        if self.editing {
            // Keep the controls the same height when the input moves into
            // the grid. Otherwise the target jumps under the pointer.
            let at = self
                .edit_target
                .or_else(|| self.selected_source())
                .map(|(r, c)| address((sheet.start.0 + r as u32, sheet.start.1 + c as u32)))
                .unwrap_or_else(|| "No visible cells".into());
            surface = surface.child(
                bar("sheet-edit")
                    .debug_selector(|| "sheet-edit".into())
                    .h(px(28.))
                    .child(at),
            );
            // The formula bar (#419): cell reference plus the shared
            // session's second host, whenever the sheet has a target cell.
            if let Some(bar) = formula_bar {
                surface = surface.child(bar);
            }
            if !self.paste.is_empty() {
                surface = surface.child(
                    bar("sheet-paste-confirm")
                        .child(button("sheet-paste-ok", "Apply".into(), A::ConfirmPaste))
                        .child(button(
                            "sheet-paste-cancel",
                            "Cancel".into(),
                            A::CancelPaste,
                        ))
                        .child(format!(
                            "{} × {} · {}",
                            self.paste.len(),
                            self.paste[0].len(),
                            visible_text(&omni_core::csv::serialize_delimited(
                                &self.paste[..3.min(self.paste.len())],
                                '\t'
                            ))
                        )),
                );
            }
        }
        match self.panel {
            Panel::None => {}
            Panel::Tools => {
                // Find stays find-only (#526): the query input no longer
                // filters, it only steps matches.
                let mut tools = bar("sheet-query")
                    .child(
                        div()
                            .w(px(146.))
                            .flex_shrink_0()
                            .key_context(crate::command_registry::KEY_CTX_SHEET_FIND)
                            .child(
                                gpui_component::input::Input::new(&self.query)
                                    .aria_label("Find")
                                    .small(),
                            ),
                    )
                    .child(button("sheet-find-prev", "Prev".into(), A::FindPrev))
                    .child(button("sheet-find-next", "Next".into(), A::Find))
                    .children(self.find_count_label(cx))
                    .child(
                        div()
                            .w(px(96.))
                            .flex_shrink_0()
                            .key_context(crate::command_registry::KEY_CTX_SHEET_GOTO)
                            .child(
                                gpui_component::input::Input::new(&self.go_to_input)
                                    .aria_label("Go To cell")
                                    .small(),
                            ),
                    )
                    .child(button("sheet-reset", "Reset".into(), A::Reset))
                    .child(button(
                        "sheet-header",
                        if self.header {
                            "Header on"
                        } else {
                            "Header off"
                        }
                        .into(),
                        A::Header,
                    ))
                    .child(button("sheet-sort-up", "A–Z".into(), A::Sort(false)))
                    .child(button("sheet-sort-down", "Z–A".into(), A::Sort(true)))
                    .child(button("sheet-profile", "Profile column".into(), A::Profile));
                if let Some(sep) = self.delimiter_label() {
                    tools = tools.child(button(
                        "sheet-delimiter",
                        format!(
                            "{} · {sep}",
                            if self.reading.delimiter.is_some() {
                                "Manual"
                            } else {
                                "Auto"
                            }
                        ),
                        A::Delimiter,
                    ));
                }
                if let Some(encoding) = self.source_encoding().filter(|e| e.is_guess()) {
                    let label = format!("Encoding · {}", encoding.label());
                    tools = tools.child(button("sheet-encoding", label, A::Encoding));
                }
                surface = surface.child(tools);
                // The filter composer (#526): predicates are managed from
                // the Tools panel against the selected column.
                let edited = self
                    .filter_edit
                    .and_then(|i| self.filters.predicates().get(i))
                    .map(|f| f.col);
                let filter_col = edited.or_else(|| self.selected_source().map(|(_, c)| c));
                let mut compose = bar("sheet-filter-composer")
                    .child("Filter".to_string())
                    .child(
                        div().w(px(130.)).flex_shrink_0().child(
                            gpui_component::input::Input::new(&self.filter_input)
                                .aria_label("Filter")
                                .small(),
                        ),
                    )
                    .child(
                        button(
                            "sheet-filter-op",
                            self.filter_op.glyph().to_string().into(),
                            A::FilterOp,
                        )
                        .accessibility_label(format!(
                            "Filter comparison: {}",
                            self.filter_op.glyph()
                        )),
                    );
                if let Some(col) = filter_col {
                    let verb = if edited.is_some() { "Update" } else { "Add on" };
                    compose = compose.child(button(
                        "sheet-filter-add",
                        format!("{verb} {}", column_label(sheet.start.1 + col as u32)),
                        A::AddFilter,
                    ));
                }
                surface = surface.child(compose);
                // The active cell's full content, wrapped (#532). The grid's
                // rows stay fixed-height; this strip is where multiline
                // values are read.
                if let Some((at, value)) = self.active_cell_detail() {
                    surface = surface.child(
                        div()
                            .id("sheet-cell-detail")
                            .flex()
                            .gap_2()
                            .px_1()
                            .py_1()
                            .w_full()
                            .flex_shrink_0()
                            .max_h(px(96.))
                            .overflow_y_scroll()
                            .text_size(px(12.))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(gpui::text!(at)),
                            )
                            .child(div().flex_1().min_w_0().child(gpui::text!(value))),
                    );
                }
            }
            Panel::Record | Panel::Source => {
                if let Some((r, _)) = self.selected_source() {
                    let text = if let Some(data) = sheet
                        .delimited
                        .as_ref()
                        .filter(|_| self.panel == Panel::Source)
                    {
                        data.layout
                            .record(&data.source, r, data.delimiter, &data.shape, |c| {
                                (
                                    &sheet.grid[r][c].text,
                                    sheet.value(&self.edits, self.sheet, r, c),
                                )
                            })
                    } else {
                        (0..sheet.cols as usize)
                            .map(|c| {
                                let label = if self.header {
                                    sheet.value(&self.edits, self.sheet, 0, c).to_owned()
                                } else {
                                    column_label(sheet.start.1 + c as u32)
                                };
                                format!("{label} = {}", sheet.value(&self.edits, self.sheet, r, c))
                            })
                            .collect::<Vec<_>>()
                            .join("   ·   ")
                    };
                    surface = surface.child(bar("sheet-detail").child(gpui::text!(format!(
                        "Row {}   {}",
                        sheet.start.0 + r as u32 + 1,
                        visible_text(&text)
                    ))));
                }
            }
            Panel::Export => {
                let e = self.export;
                let scope = match e.scope {
                    Scope::Selection => "Selection",
                    Scope::Visible => "Visible rows",
                    Scope::Sheet => "Sheet",
                    Scope::Workbook => "Each sheet",
                };
                let mut options = bar("sheet-export-options")
                    .child(button("sheet-export-scope", scope.into(), A::Scope))
                    .child(button(
                        "sheet-export-type",
                        e.format.ext().to_uppercase(),
                        A::Format,
                    ))
                    .child(button(
                        "sheet-export-run",
                        if self.shell.load.exporting.is_some() {
                            "Cancel"
                        } else {
                            "Write copy"
                        }
                        .into(),
                        A::Export,
                    ))
                    .child(button(
                        "sheet-header-toggle",
                        if self.header {
                            "Header on"
                        } else {
                            "Header off"
                        }
                        .into(),
                        A::Header,
                    ));
                if matches!(e.format, Format::Json | Format::Jsonl) {
                    options = options
                        .child(button(
                            "sheet-nulls",
                            if e.nulls {
                                "Empty → null"
                            } else {
                                "Empty → string"
                            }
                            .into(),
                            A::Nulls,
                        ))
                        .child(button(
                            "sheet-keys",
                            if e.letters {
                                "Column letters"
                            } else {
                                "Suffix duplicate keys"
                            }
                            .into(),
                            A::Keys,
                        ));
                }
                if matches!(
                    e.format,
                    Format::Xlsx | Format::Ods | Format::Json | Format::Jsonl
                ) {
                    options = options.child(button(
                        "sheet-types",
                        if e.all_text {
                            "All text"
                        } else {
                            "Keep numbers and booleans"
                        }
                        .into(),
                        A::Types,
                    ));
                }
                if e.format == Format::Pdf {
                    options = options
                        .child(button(
                            "sheet-pdf-orientation",
                            match e.orientation {
                                Orientation::Auto => "Auto orientation",
                                Orientation::Portrait => "Portrait",
                                Orientation::Landscape => "Landscape",
                            }
                            .into(),
                            A::Orientation,
                        ))
                        .child(button(
                            "sheet-pdf-fit",
                            if e.split_columns {
                                "Continue columns on more pages"
                            } else {
                                "Fit all columns on one page"
                            }
                            .into(),
                            A::Fit,
                        ));
                }
                surface = surface.child(options);
                if let Some((rows, cols)) = self.export_bounds() {
                    let all = matches!(e.scope, Scope::Sheet | Scope::Workbook);
                    let sample = rows
                        .clone()
                        .take(4)
                        .map(|r| if all { r } else { self.order[r] })
                        .collect::<Vec<_>>();
                    // Limit preview work for wide sheets. The writer always
                    // processes the full requested rectangle.
                    let sample_cols = cols.start..cols.end.min(cols.start + 12);
                    let data = ExportData {
                        sheet,
                        edits: &self.edits,
                        index: self.sheet,
                        rows: &sample,
                        cols: sample_cols,
                        header: self.header,
                    };
                    let preview = data
                        .encode(e, true)
                        .map(|b| {
                            String::from_utf8_lossy(&b)
                                .chars()
                                .take(600)
                                .collect::<String>()
                        })
                        .unwrap_or_else(|e| e.to_string());
                    let range = match e.scope {
                        Scope::Selection => self.selection_label().unwrap_or_default(),
                        Scope::Workbook => format!("{} sheets", sheet.sheet_names.len()),
                        _ => format!("{} × {}", rows.len(), cols.len()),
                    };
                    let hidden = if e.scope == Scope::Workbook {
                        "all sheets including hidden"
                    } else if all {
                        "includes filtered rows"
                    } else {
                        "visible order only"
                    };
                    let destination = name(&self.path);
                    let revision = self.edits.revision();
                    let details =
                        format!("Revision {revision} · {range} · {hidden} · beside {destination}");
                    let losses = "Values only · formulas, macros, styles and objects omitted · dates as text";
                    surface = surface
                        .child(bar("sheet-export-range").child(details))
                        .child(bar("sheet-export-loss").child(losses));
                    if sheet.delimited.is_none() {
                        surface = surface.child(
                            bar("sheet-export-hidden")
                                .child("Rows hidden by the workbook are included"),
                        );
                    }
                    if matches!(e.format, Format::Csv | Format::Tsv) {
                        surface = surface.child(bar("sheet-open-risk").child(
                            "Spreadsheet apps may interpret text as formulas, dates or numbers",
                        ));
                    }
                    surface = surface.child(
                        bar("sheet-preview").child(format!("Sample · {}", visible_text(&preview))),
                    );
                } else {
                    surface = surface
                        .child(bar("sheet-no-range").child("Select cells to preview and export"));
                }
            }
        }
        if let Some(msg) = &self.save_status {
            surface = surface.child(bar("sheet-status").child(msg.clone()));
        }
        surface.into_any_element()
    }
}

/// Windowed-test seams for #417: read-only observation of the session
/// state plus the two inputs the windowed flow needs (sort and click
/// geometry). No production behavior lives here.
#[cfg(test)]
impl SheetView {
    pub(crate) fn grid_focus_for_test(&self) -> gpui::FocusHandle {
        self.shell.focus.clone()
    }

    pub(crate) fn selection_source_for_test(&self) -> Option<(usize, usize)> {
        self.selected_source()
    }

    /// The raw selection head, so tests can observe a cleared selection
    /// (`selected_source` falls back to the first cell when it is `None`).
    pub(crate) fn selection_head_for_test(&self) -> Option<CellRef> {
        self.selection.map(|(_, head)| head)
    }

    pub(crate) fn cell_value_for_test(&self, r: usize, c: usize) -> String {
        let sheet = self.loaded.as_ref().expect("sheet loaded");
        sheet.value(&self.edits, self.sheet, r, c).to_owned()
    }

    /// `(session target, live input text)` while an inline edit is open.
    pub(crate) fn cell_edit_draft_for_test(
        &self,
        cx: &App,
    ) -> Option<((usize, usize, usize), String)> {
        let target = self.cell_edit.as_ref()?.target();
        Some((target, self.edit_input.read(cx).value().to_string()))
    }

    /// Which surface hosts the open session, for the #419 swap tests.
    pub(crate) fn cell_edit_host_for_test(&self) -> Option<omni_core::sheet_edit::EditHost> {
        self.cell_edit.as_ref().map(|session| session.host())
    }

    /// The current status-pill message, so the #421 save/close matrix can
    /// observe what the viewer reports.
    pub(crate) fn save_status_for_test(&self) -> Option<String> {
        self.save_status.clone()
    }

    /// The pure refusal verdict for this sheet as it stands (the same
    /// evaluation `save_edits` runs before any byte exists), so tests can
    /// compare the dispatched message against the pure one.
    pub(crate) fn refusal_reason_for_test(&self) -> Option<String> {
        self.loaded.as_ref().and_then(|l| l.refusal(&self.path))
    }

    pub(crate) fn editor_focus_for_test(&self, cx: &App) -> gpui::FocusHandle {
        self.edit_input.read(cx).focus_handle(cx)
    }

    /// What the Find & sort panel's A–Z / Z–A buttons do to the visual
    /// order, without routing through the toolbar UI.
    pub(crate) fn sort_column_for_test(&mut self, col: usize, desc: bool) {
        self.sort = Some((col, desc));
        self.refresh_order();
    }

    /// The inverse of `cell_at`: the window point at the center of the
    /// given `(visual_row, col)` cell, for synthesized clicks.
    pub(crate) fn cell_point_for_test(
        &self,
        visual_row: usize,
        col: usize,
    ) -> Option<gpui::Point<gpui::Pixels>> {
        let sheet = self.loaded.as_ref()?;
        if visual_row >= self.order.len() || col >= sheet.cols as usize {
            return None;
        }
        let z = self.zoom_scale();
        let scroll_top = (-px_f64(self.scroll_offset.y)).max(0.0);
        let x = px_f64(self.viewport_bounds.origin.x) + self.screen_x(col) + self.col_w(col) / 2.0;
        let y = px_f64(self.viewport_bounds.origin.y)
            + (visual_row as f64 + 0.5) * (ROW_HEIGHT * z)
            - scroll_top;
        Some(point(px(x as f32), px(y as f32)))
    }

    /// Open the Tools panel and focus the find field with `query` typed
    /// into it (#530).
    pub(crate) fn open_find_for_test(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panel = Panel::Tools;
        let query = query.to_owned();
        self.query.update(cx, |input, cx| {
            input.set_text(query, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn active_cell_detail_for_test(&self) -> Option<(String, String)> {
        self.active_cell_detail()
    }

    pub(crate) fn screen_x_for_test(&self, col: usize) -> f64 {
        self.screen_x(col)
    }

    pub(crate) fn find_count_for_test(&self, cx: &App) -> Option<String> {
        self.find_count_label(cx)
    }

    /// The grid's `(rows, cols)` used-range shape, for structural tests.
    pub(crate) fn grid_shape_for_test(&self) -> (u32, u32) {
        self.loaded
            .as_ref()
            .map(|s| (s.rows, s.cols))
            .unwrap_or((0, 0))
    }

    /// The current visual (sorted) row order, for asserting rendered order.
    pub(crate) fn visual_order_for_test(&self) -> Vec<usize> {
        self.order.as_ref().clone()
    }

    /// The chip labels of the active predicates (#526).
    pub(crate) fn filter_chips_for_test(&self) -> Vec<String> {
        self.filters
            .predicates()
            .iter()
            .map(|f| f.chip_label(|col| column_label(col as u32)))
            .collect()
    }

    pub(crate) fn show_tools_for_test(&mut self, cx: &mut Context<Self>) {
        self.panel = Panel::Tools;
        cx.notify();
    }

    /// Add a predicate exactly as the Tools panel's Add button does (#526).
    pub(crate) fn add_filter_for_test(
        &mut self,
        col: usize,
        op: omni_core::sheet_edit::FilterOp,
        operand: &str,
    ) {
        self.filters.add(omni_core::sheet_edit::SheetFilter {
            col,
            op,
            operand: operand.to_owned(),
        });
        self.refresh_order();
    }

    /// Remove a chip exactly as its `×` button does (#526).
    pub(crate) fn remove_filter_for_test(&mut self, index: usize) {
        self.filters.remove(index);
        self.refresh_order();
    }

    /// The paste-confirm flow exactly as the `Paste TSV…` and `Apply`
    /// buttons run it (#527), for driving a large block paste.
    pub(crate) fn run_paste_flow_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_action(SheetAction::Paste, window, cx);
        self.run_action(SheetAction::ConfirmPaste, window, cx);
    }

    /// How many history steps the edit session holds (a batch is one).
    pub(crate) fn undo_step_count_for_test(&self) -> usize {
        self.edits.undo_step_count()
    }

    /// The toolbar Undo exactly as the Undo button runs it (structural
    /// outcomes mirror onto the grid, #529).
    pub(crate) fn run_undo_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_action(SheetAction::Undo, window, cx);
    }

    /// The chip's edit click, then the composer's Update with `operand`.
    pub(crate) fn edit_filter_for_test(
        &mut self,
        index: usize,
        operand: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_action(SheetAction::EditFilter(index), window, cx);
        let operand = operand.to_owned();
        self.filter_input
            .update(cx, |input, cx| input.set_text(operand, window, cx));
        self.run_action(SheetAction::AddFilter, window, cx);
    }

    /// Discard edits as the toolbar button does once they were exported.
    pub(crate) fn discard_exported_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.exported_revision = Some(self.edits.revision());
        self.run_action(SheetAction::DiscardCopy, window, cx);
    }

    pub(crate) fn toggle_source_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_action(SheetAction::Panel(Panel::Source), window, cx);
    }

    /// The window point at the center of column `col`'s header cell (the
    /// header sits directly above the list viewport), for synthesized
    /// header-click sorts (#525).
    pub(crate) fn header_point_for_test(&self, col: usize) -> Option<gpui::Point<gpui::Pixels>> {
        let sheet = self.loaded.as_ref()?;
        if col >= sheet.cols as usize {
            return None;
        }
        let z = self.zoom_scale();
        let x = px_f64(self.viewport_bounds.origin.x) + self.screen_x(col) + self.col_w(col) / 2.0;
        let y = px_f64(self.viewport_bounds.origin.y) - (HEADER_HEIGHT * z) / 2.0;
        Some(point(px(x as f32), px(y as f32)))
    }

    /// The logical width of column `col`, for asserting resize state (#528).
    pub(crate) fn col_width_for_test(&self, col: usize) -> f64 {
        self.col_widths.width(col)
    }

    /// The window point on column `col`'s header resize handle (its right
    /// border), for synthesized drag-resize gestures (#528).
    pub(crate) fn header_border_point_for_test(
        &self,
        col: usize,
    ) -> Option<gpui::Point<gpui::Pixels>> {
        let sheet = self.loaded.as_ref()?;
        if col >= sheet.cols as usize {
            return None;
        }
        let z = self.zoom_scale();
        let x = px_f64(self.viewport_bounds.origin.x) + self.screen_x(col) + self.col_w(col) - 3.0;
        let y = px_f64(self.viewport_bounds.origin.y) - (HEADER_HEIGHT * z) / 2.0;
        Some(point(px(x as f32), px(y as f32)))
    }

    pub(crate) fn resize_column_for_test(&mut self, col: usize, width: f64) {
        self.col_widths.resize(col, width);
    }
}

impl SheetView {
    /// Mirror a structural step `SheetEdits` just recorded, undid or redid
    /// onto the grid (#529). Undoing a delete restores its snapshot; every
    /// other step shifts the live grid.
    fn mirror_structure(&mut self, op: omni_core::sheet_edit::StructureOp, undo: bool) {
        use omni_core::sheet_edit::StructureOp as Op;
        let Some(current) = self.loaded.clone() else {
            return;
        };
        let step = if undo { op.inverse() } else { op };
        let next = if undo && op.is_deletion() {
            self.struct_snapshots.pop()
        } else {
            None
        }
        .unwrap_or_else(|| Arc::new(current.restructured(step)));
        if !undo && op.is_deletion() {
            self.struct_snapshots.push(current);
        }
        self.loaded = Some(next);
        // Column-bound view state follows its columns.
        match step {
            Op::InsertCols { at, count } => {
                self.filters.insert_columns(at, count);
                self.col_widths.insert_columns(at, count);
                self.sort = self
                    .sort
                    .map(|(c, desc)| (if c >= at { c + count } else { c }, desc));
            }
            Op::DeleteCols { at, count } => {
                self.filters.remove_columns(at, count);
                self.col_widths.remove_columns(at, count);
                self.sort = self
                    .sort
                    .filter(|(c, _)| !(at..at + count).contains(c))
                    .map(|(c, desc)| (if c >= at + count { c - count } else { c }, desc));
            }
            Op::InsertRows { .. } | Op::DeleteRows { .. } => {}
        }
        self.filter_edit = None;
        self.resize_drag = None;
        self.drag_last = None;
        self.close_editor();
        self.paste.clear();
        // Source rows moved, so the selection keeps its place on screen
        // instead of following them.
        let head = self.selection.take().map(|(_, head)| head);
        self.recompute_order();
        self.selection = head
            .and_then(|head| self.clamp_cell(head))
            .map(|cell| (cell, cell));
    }

    /// The structural verb bodies (#529): the op anchors at the selection
    /// head's used-range coordinates.
    fn structural_from_selection(
        &mut self,
        vertical: bool,
        insert: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use omni_core::sheet_edit::StructureOp as Op;
        // An open cell edit lands first, never dropped.
        if self.cell_edit.is_some() {
            self.commit_cell_edit(None, window, cx);
        }
        let Some(sheet) = self.loaded.clone().filter(|s| !s.is_empty()) else {
            return;
        };
        let refusal = if !insert && self.selection.is_none() {
            Some("Select a cell first")
        } else if !insert && (if vertical { sheet.rows } else { sheet.cols }) == 1 {
            Some("A sheet keeps at least one row and column")
        } else {
            None
        };
        if let Some(reason) = refusal {
            self.save_status = Some(reason.into());
            cx.notify();
            return;
        }
        let Some((r, c)) = self.selected_source() else {
            return;
        };
        let op = match (vertical, insert) {
            (true, true) => Op::InsertRows { at: r, count: 1 },
            (true, false) => Op::DeleteRows { at: r, count: 1 },
            (false, true) => Op::InsertCols { at: c, count: 1 },
            (false, false) => Op::DeleteCols { at: c, count: 1 },
        };
        let head = self.selection.map(|(_, head)| head).or(self.first_cell());
        self.edits.apply_structure(self.sheet as usize, op);
        self.mirror_structure(op, false);
        // Undo and Save live in Edit mode.
        self.editing = true;
        self.formulas = false;
        self.save_status = Some("Unsaved changes".into());
        self.selection = head
            .and_then(|head| self.clamp_cell(head))
            .map(|cell| (cell, cell));
        if vertical && insert {
            // A sort can place the blank row elsewhere, a filter can hide it.
            match self.order.iter().position(|&row| row == r) {
                Some(visual) => {
                    let cell = (sheet.start.0 + visual as u32, sheet.start.1 + c as u32);
                    self.selection = Some((cell, cell));
                }
                None => self.save_status = Some("Inserted row is hidden by the filters".into()),
            }
        }
        cx.notify();
    }
}

impl SheetView {
    /// Back to the state before the workbook arrived.
    #[cfg(test)]
    pub(crate) fn unload_for_test(&mut self, cx: &mut Context<Self>) {
        self.loaded = None;
        self.shell.load.probed = false;
        // A reload restarts the loading clock (#776): a stale one would
        // flash "Loading…" on the first frame.

        cx.notify();
    }

    /// Why a row or column edit cannot run right now (#726).
    fn structural_reason(&self, command: crate::viewer_commands::SheetCommand) -> Option<String> {
        use crate::viewer_commands::SheetCommand;
        let (vertical, insert) = match command {
            SheetCommand::InsertRow => (true, true),
            SheetCommand::DeleteRow => (true, false),
            SheetCommand::InsertColumn => (false, true),
            SheetCommand::DeleteColumn => (false, false),
            _ => return None,
        };
        let sheet = self.loaded.as_ref()?;
        if let Some(reason) = sheet.refusal(&self.path) {
            return Some(reason);
        }
        if !insert && self.selection.is_none() {
            return Some("Select a cell first".into());
        }
        if !insert && (if vertical { sheet.rows } else { sheet.cols }) <= 1 {
            return Some("A sheet keeps at least one row and column".into());
        }
        None
    }

    /// What the view can run right now: exports need the loaded workbook,
    /// Paste TSV needs Edit mode, and structural edits follow
    /// [`Self::structural_reason`].
    fn offers_command(&self, command: &Command) -> bool {
        use crate::viewer_commands::{SheetCommand, ViewerCommand};
        if crate::command_registry::is_export(command) && !self.is_loaded() {
            return false;
        }
        match command {
            Command::Viewer(ViewerCommand::Sheet(SheetCommand::PasteTsv)) => {
                self.editing && self.is_loaded()
            }
            Command::Viewer(ViewerCommand::Sheet(sheet_cmd)) => {
                self.structural_reason(*sheet_cmd).is_none()
            }
            _ => true,
        }
    }

    /// The context menu: the rows the gate offers for this spreadsheet, with
    /// the Edit/View row's state-dependent label.
    pub(crate) fn menu_entries(&self) -> Vec<crate::viewer_shell::ViewerMenuEntry> {
        use crate::viewer_commands::{SheetCommand, ViewerCommand};
        let export_only = self
            .loaded
            .as_ref()
            .is_some_and(|sheet| sheet.refusal(&self.path).is_some());
        let edit_label = if self.editing {
            "View Spreadsheet"
        } else if export_only {
            "Edit Values Copy"
        } else {
            "Edit Spreadsheet"
        };
        crate::offer::menu(
            &self.path,
            omni_core::ViewerKind::Sheet,
            Default::default(),
            &self.shell.facts,
            |c| {
                matches!(
                    c,
                    Command::Convert
                        | Command::EditMetadata
                        | Command::Viewer(ViewerCommand::Sheet(_))
                )
            },
            |c| self.offers_command(c),
        )
        .label_for(
            Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
            edit_label.to_owned(),
        )
        .build()
    }
}

impl Render for SheetView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let run_cb = self.shell.workspace_run.clone();
        // The context menu is generated once per open (ViewerShell).
        let rows = self.menu_entries();
        let context_menu = move |menu: PopupMenu, w: &mut Window, _: &mut Context<PopupMenu>| {
            crate::viewer_shell::fill_popup_menu(menu, &rows, &run_cb, w)
        };

        let content: AnyElement = if let Some(reason) = self.shell.load.error.clone() {
            crate::viewer_shell::render_error_card(
                &name(&self.path),
                &[format!(
                    "Format: {}",
                    spreadsheet_format_from_extension(&self.path).unwrap_or("Sheet")
                )],
                None,
                None,
                &reason,
                |this, w, cx| this.reload(w, cx),
                &self.shell,
                cx,
            )
        } else if !self.shell.load.probed {
            div()
                .size_full()
                .child({
                    let due =
                        crate::surface_a11y::loading_due(true, &mut self.shell.load.loading_since);

                    crate::surface_a11y::loading_element(due, cx)
                })
                .into_any_element()
        } else {
            let row_count = self.order.len();
            let weak = cx.weak_entity();
            let empty = self.loaded.as_ref().is_some_and(|s| s.is_empty());
            let list = uniform_list(
                ("sheet-rows", self.shell.watch.generation()),
                row_count,
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .filter(|i| *i < this.order.len())
                        .collect::<Vec<_>>()
                        .into_iter()
                        .map(|i| this.render_sheet_row(i, cx))
                        .collect()
                }),
            )
            .track_scroll(&self.scroll)
            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            .with_decoration(VisibilityTracker { weak })
            .flex_1()
            .min_h_0();

            let mut body = div()
                .relative()
                .flex()
                .flex_col()
                .h_full()
                .min_h_0()
                .child(self.render_sheet_strip(cx))
                .child(self.render_header(cx))
                .child(list);
            if empty {
                body = body.child(
                    div()
                        .absolute()
                        .inset_0()
                        .top(px(STRIP_HEIGHT as f32))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(cx.theme().muted_foreground)
                        .child("Empty sheet"),
                );
            }
            body.into_any_element()
        };

        let surface = self
            .shell
            .surface(
                "sheet-viewer-surface",
                crate::command_registry::KEY_CTX_SHEET,
            )
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            .bg(cx.theme().background)
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_key_down(cx.listener(Self::on_surface_key_down))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll_wheel))
            .child(self.controls(cx))
            .child(div().flex_1().min_h_0().relative().child(content))
            .children(self.loaded.as_ref().and_then(|sheet| {
                let name = sheet.sheet_names.get(self.sheet as usize)?;
                Some(announce("sheet-announcement", format!("Sheet {name}")))
            }))
            // The grid is painted, so the selected cell is said instead.
            .children(self.loaded.as_ref().and_then(|sheet| {
                let (r, c) = self.selected_source()?;
                Some(announce(
                    "cell-announcement",
                    format!(
                        "Cell {} {}",
                        address((sheet.start.0 + r as u32, sheet.start.1 + c as u32)),
                        self.raw_value(sheet, r, c)
                    ),
                ))
            }));

        div()
            .id("sheet-viewer-menu")
            .size_full()
            .child(surface.context_menu(context_menu))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn restructured_shifts_cells_and_formula_addresses() {
        use omni_core::sheet_edit::StructureOp as Op;
        let mut sheet = manual_loaded(WorkbookContainer::Xlsx);
        sheet.start = (4, 1);
        sheet.grid = grid_from(&[&["a", "b"], &["c", "d"], &["e", "f"]]);
        (sheet.rows, sheet.cols) = (3, 2);
        sheet.inventory.formulas.insert((5, 2), "=X".into());

        // Hidden rows move with their cells.
        let mut concealed = sheet.clone();
        let first = concealed.start.0;
        concealed.inventory.concealed = Some(hidden::Hidden {
            rows: [first + 1].into(),
            ..Default::default()
        });
        let moved = concealed.restructured(Op::InsertRows { at: 1, count: 2 });
        let rows = moved.inventory.concealed.unwrap().rows;
        assert_eq!(rows, [first + 3].into());

        let out = sheet.restructured(Op::InsertRows { at: 1, count: 2 });
        assert_eq!((out.rows, out.cols, out.used_cells), (5, 2, 6));
        assert_eq!(out.grid[1][0].text, "");
        assert_eq!(out.grid[3][1].text, "d");
        assert_eq!(out.formula(3, 1), Some("=X"));
        let out = sheet.restructured(Op::DeleteRows { at: 1, count: 1 });
        assert_eq!((out.rows, &*out.grid[1][0].text), (2, "e"));
        assert!(out.inventory.formulas.is_empty());
        let out = sheet.restructured(Op::InsertCols { at: 1, count: 1 });
        assert_eq!((out.cols, &*out.grid[0][2].text), (3, "b"));
        assert_eq!(out.formula(1, 2), Some("=X"));
        let out = sheet.restructured(Op::DeleteCols { at: 0, count: 1 });
        assert_eq!((out.cols, &*out.grid[2][0].text), (1, "f"));
    }

    #[::core::prelude::v1::test]
    fn column_labels_follow_spreadsheet_ordering() {
        assert_eq!(column_label(0), "A");
        assert_eq!(column_label(1), "B");
        assert_eq!(column_label(25), "Z");
        assert_eq!(column_label(26), "AA");
        assert_eq!(column_label(27), "AB");
        assert_eq!(column_label(51), "AZ");
        assert_eq!(column_label(52), "BA");
        assert_eq!(column_label(701), "ZZ");
        assert_eq!(column_label(702), "AAA");
        assert_eq!(column_label(703), "AAB");
    }

    #[::core::prelude::v1::test]
    fn number_rendering_trims_and_aligns() {
        assert_eq!(trim_number(2.0), "2");
        assert_eq!(trim_number(-3.0), "-3");
        assert_eq!(trim_number(2.5), "2.5");
        assert_eq!(trim_number(3.14159265), "3.14159265");
        assert_eq!(trim_number(0.1), "0.1");
        assert_eq!(trim_number(-0.0), "0");
        assert_eq!(trim_number(1e20), "100000000000000000000");
        assert_eq!(trim_number(f64::NAN), "#NUM!");
        assert_eq!(trim_number(f64::INFINITY), "#NUM!");
    }

    #[::core::prelude::v1::test]
    fn date_duration_and_bool_values_render_as_displayed() {
        assert_eq!(format_datetime_parts(2024, 2, 29, 0, 0, 0), "2024-02-29");
        assert_eq!(
            format_datetime_parts(2024, 2, 29, 9, 7, 3),
            "2024-02-29 09:07:03"
        );
        assert_eq!(format_duration(0.0), "0:00:00");
        // 4.5 hours.
        assert_eq!(format_duration(0.1875), "4:30:00");
        // 26h10m — hours may exceed 24.
        assert_eq!(format_duration(26.0 / 24.0 + 10.0 / 1440.0), "26:10:00");
        assert_eq!(format_value(&Data::Bool(true)).unwrap().text, "TRUE");
        let cell = format_value(&Data::Bool(false)).unwrap();
        assert_eq!(cell.text, "FALSE");
        assert!(!cell.numeric);

        let int_cell = format_value(&Data::Int(-42)).unwrap();
        assert_eq!(int_cell.text, "-42");
        assert!(int_cell.numeric);

        let float_cell = format_value(&Data::Float(2.0)).unwrap();
        assert_eq!(float_cell.text, "2");
        assert!(float_cell.numeric);

        let string_cell = format_value(&Data::String("hello".into())).unwrap();
        assert_eq!(string_cell.text, "hello");
        assert!(!string_cell.numeric);

        assert_eq!(format_value(&Data::Empty), None);
        assert_eq!(
            format_value(&Data::Error(calamine::CellErrorType::Div0))
                .unwrap()
                .text,
            "#DIV/0!"
        );
        assert_eq!(
            format_value(&Data::Error(calamine::CellErrorType::Value))
                .unwrap()
                .text,
            "#VALUE!"
        );
        assert_eq!(
            format_value(&Data::DateTimeIso("2024-01-02T03:04:05".into()))
                .unwrap()
                .text,
            "2024-01-02T03:04:05"
        );
    }

    #[::core::prelude::v1::test]
    fn datetimes_render_via_excel_serial_epoch() {
        // Excel serial 1 = 1900-01-01.
        let dt = Data::DateTime(calamine::ExcelDateTime::new(
            1.0,
            calamine::ExcelDateTimeType::DateTime,
            false,
        ));
        assert_eq!(format_value(&dt).unwrap().text, "1900-01-01");

        // Serial 45000.5 = 2023-03-15 12:00:00 (45000 days after 1899-12-30).
        let dt = Data::DateTime(calamine::ExcelDateTime::new(
            45000.5,
            calamine::ExcelDateTimeType::DateTime,
            false,
        ));
        assert_eq!(format_value(&dt).unwrap().text, "2023-03-15 12:00:00");

        // Serial 45000 (whole days) renders date-only.
        let dt = Data::DateTime(calamine::ExcelDateTime::new(
            45000.0,
            calamine::ExcelDateTimeType::DateTime,
            false,
        ));
        assert_eq!(format_value(&dt).unwrap().text, "2023-03-15");

        // Durations render as elapsed h:mm:ss.
        let dt = Data::DateTime(calamine::ExcelDateTime::new(
            4.5 / 24.0,
            calamine::ExcelDateTimeType::TimeDelta,
            false,
        ));
        let cell = format_value(&dt).unwrap();
        assert_eq!(cell.text, "4:30:00");
        assert!(cell.numeric);
    }

    fn grid_from(rows: &[&[&str]]) -> Vec<Vec<SheetCell>> {
        rows.iter()
            .map(|row| {
                row.iter()
                    .map(|t| SheetCell {
                        text: (*t).to_owned(),
                        numeric: false,
                        kind: CellKind::Text,
                    })
                    .collect()
            })
            .collect()
    }

    #[::core::prelude::v1::test]
    fn delimited_text_loads_as_a_single_sheet_grid_and_copies_tsv() {
        let dir = std::env::temp_dir().join(format!("omni-sheet-csv-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("exports.csv");
        fs::write(&path, "Name,Qty\nWidget,4\nGadget,\n").unwrap();
        let stamp = Stamp::default();
        let outcome = load_delimited_sheet(&path, stamp, 0, Reading::default());
        // The stale sheet index clamps to the single sheet.
        let (sheet, loaded) = match outcome.result {
            Ok((sheet, loaded)) => (sheet, loaded),
            Err(e) => panic!("csv must load: {e:?}"),
        };
        assert_eq!(sheet, 0);
        assert_eq!(loaded.sheet_names, vec!["exports"]);
        assert_eq!((loaded.rows, loaded.cols), (3, 2));
        assert_eq!(loaded.cell((0, 0)).text, "Name");
        assert_eq!(loaded.cell((1, 1)).text, "4");
        assert!(loaded.cell((1, 1)).numeric);
        assert_eq!(loaded.cell((2, 1)).text, "");
        // The used range renders through the same grid model and a
        // selection copies as TSV.
        let range = loaded.grid.clone();
        assert_eq!(
            selection_tsv(&[0, 1], 0..2, |r, c| &range[r][c].text),
            "Name\tQty\nWidget\t4"
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn date_columns_open_wide_enough_for_their_dates() {
        let mut sheet = manual_loaded(WorkbookContainer::Delimited);
        sheet.grid = grid_from(&[
            &["day", "at", "note"],
            &["2026-12-26", "2026-12-26 18:30:00", "a rather long remark"],
        ]);
        (sheet.rows, sheet.cols) = (2, 3);
        let widths = sheet.column_widths();
        assert!(widths.width(0) >= text_width(10));
        assert!(widths.width(1) >= text_width(19));
        assert_eq!(widths.width(2), COL_WIDTH);
    }

    #[test]
    fn a_latin1_csv_opens_and_saves_in_its_own_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kunden.csv");
        let original = b"Name;Ort\r\nM\xfcller;K\xf6ln\r\nSmith;\x80uro\r\n";
        fs::write(&path, original).unwrap();
        let (_, sheet) = load_workbook_sheet(&path, 0).result.unwrap();
        assert_eq!(sheet.grid[1][0].text, "Müller");
        assert_eq!(sheet.grid[2][1].text, "€uro");

        let mut edits = SheetEdits::default();
        edits.set_cell(0, 1, 1, "Köln", "Münster".into());
        perform_save(&path, &sheet, &edits, 0).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            b"Name;Ort\r\nM\xfcller;M\xfcnster\r\nSmith;\x80uro\r\n"
        );

        // A character the encoding lacks refuses instead of switching to UTF-8.
        fs::write(&path, original).unwrap();
        edits.set_cell(0, 2, 0, "Smith", "→".into());
        let refused = perform_save(&path, &sheet, &edits, 0).unwrap_err();
        assert!(refused.message().contains("cannot store “→”"));
        assert_eq!(fs::read(&path).unwrap(), original);

        let mac = Reading {
            encoding: Some(SourceEncoding::CHOICES[1]),
            ..Reading::default()
        };
        fs::write(&path, b"a,\x8e\n").unwrap();
        let (_, sheet) = load_as(&path, 0, mac).result.unwrap();
        assert_eq!(sheet.grid[0][1].text, "é", "the choice wins");
    }

    #[::core::prelude::v1::test]
    fn delimited_text_past_the_cap_shows_the_too_large_card() {
        let dir = std::env::temp_dir().join(format!("omni-sheet-csv-cap-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("huge.csv");
        // 700,000 rows x 3 cells passes the 2,000,000-cell cap while the
        // fixture stays a few megabytes.
        let mut text = String::with_capacity(6 * 700_000);
        for _ in 0..700_000 {
            text.push_str("1,2,3\n");
        }
        fs::write(&path, text).unwrap();
        let outcome = load_delimited_sheet(&path, Stamp::default(), 0, Reading::default());
        match outcome.result {
            Err(LoadError::TooLarge { cells }) => assert!(cells > MAX_SHEET_CELLS),
            _ => panic!("past the cap must reject"),
        }
        fs::remove_dir_all(dir).ok();
    }

    #[::core::prelude::v1::test]
    fn selection_copies_tsv_rows_and_cells() {
        let grid = grid_from(&[&["Name", "Qty"], &["Widget", "4"], &["Gadget", ""]]);
        assert_eq!(
            selection_tsv(&[0, 1], 0..2, |r, c| &grid[r][c].text),
            "Name\tQty\nWidget\t4"
        );
        assert_eq!(
            selection_tsv(&[1, 2], 0..2, |r, c| &grid[r][c].text),
            "Widget\t4\nGadget\t"
        );
        assert_eq!(selection_tsv(&[0], 1..2, |r, c| &grid[r][c].text), "Qty");
    }

    fn write_fixture(path: &Path, build: impl FnOnce(&mut rust_xlsxwriter::Workbook)) {
        let mut book = rust_xlsxwriter::Workbook::new();
        build(&mut book);
        book.save(path).unwrap();
    }

    #[::core::prelude::v1::test]
    fn load_reads_values_sheets_and_clamps_requested_index() {
        let dir = std::env::temp_dir().join(format!("omni-sheet-load-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.xlsx");
        write_fixture(&path, |book| {
            let data = book.add_worksheet().set_name("Data").unwrap();
            data.write(0, 0, "Name").unwrap();
            data.write(0, 1, "Qty").unwrap();
            data.write(1, 0, "Widget").unwrap();
            data.write(1, 1, 4).unwrap();
            data.write(2, 0, 2.5).unwrap();
            data.write(2, 1, true).unwrap();
            data.write_formula(3, 0, rust_xlsxwriter::Formula::new("1+1").set_result("2"))
                .unwrap();
            // A date-formatted serial renders as a datetime.
            let date_fmt = rust_xlsxwriter::Format::new().set_num_format("yyyy-mm-dd");
            data.write_number_with_format(4, 0, 45000.0, &date_fmt)
                .unwrap();

            let grid = book.add_worksheet().set_name("Grid").unwrap();
            for r in 0..200u32 {
                for c in 0..100u16 {
                    grid.write(r, c, (r * 100 + u32::from(c)) as i64).unwrap();
                }
            }
        });

        let outcome = load_workbook_sheet(&path, 99);
        let (active, sheet) = outcome.result.expect("fixture should load");
        // Requested index clamps to the last sheet.
        assert_eq!(active, 1);
        assert_eq!(
            sheet.sheet_names,
            vec!["Data".to_owned(), "Grid".to_owned()]
        );
        assert_eq!(sheet.rows, 200);
        assert_eq!(sheet.cols, 100);
        assert_eq!(sheet.used_cells, 20_000);
        assert_eq!(sheet.cell((0, 0)).text, "0");

        // Sheet 0 keeps real addressing and value rendering.
        let outcome = load_workbook_sheet(&path, 0);
        let (_, sheet) = outcome.result.expect("sheet 0 should load");
        assert_eq!(sheet.start, (0, 0));
        assert_eq!(sheet.cell((0, 0)).text, "Name");
        assert!(!sheet.cell((0, 0)).numeric);
        assert_eq!(sheet.cell((1, 1)).text, "4");
        assert!(sheet.cell((1, 1)).numeric);
        assert_eq!(sheet.cell((2, 0)).text, "2.5");
        assert_eq!(sheet.cell((2, 1)).text, "TRUE");
        // Cached formula result, not recalculated.
        assert_eq!(sheet.cell((3, 0)).text, "2");
        assert!(sheet.cell((3, 0)).numeric);
        // Date-formatted serial renders date-only.
        assert_eq!(sheet.cell((4, 0)).text, "2023-03-15");

        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn load_reports_oversized_used_ranges_without_materializing_strings() {
        let dir = std::env::temp_dir().join(format!("omni-sheet-big-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.xlsx");
        write_fixture(&path, |book| {
            let sheet = book.add_worksheet().set_name("Huge").unwrap();
            // Corner cells only: the used-range box exceeds the budget while the
            // file stays tiny, exercising the cap without a giant fixture.
            sheet.write(0, 0, "corner").unwrap();
            sheet.write(1_600, 1_300, "far").unwrap();
        });

        let outcome = load_workbook_sheet(&path, 0);
        match outcome.result {
            Err(LoadError::TooLarge { cells }) => {
                assert_eq!(cells, 1_601 * 1_301);
                assert!(
                    outcome
                        .result
                        .err()
                        .unwrap()
                        .reason()
                        .contains("Sheet too large"),
                    "reason should mention the display cap"
                );
            }
            other => panic!("expected TooLarge, got {other:?}"),
        }

        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn load_rejects_corrupt_and_empty_files_cleanly() {
        let dir = std::env::temp_dir().join(format!("omni-sheet-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let corrupt = dir.join("corrupt.xlsx");
        fs::write(&corrupt, b"definitely not a zip archive").unwrap();
        let outcome = load_workbook_sheet(&corrupt, 0);
        assert!(outcome.result.is_err());
        assert!(outcome.stamp.exists);

        let empty = dir.join("empty.xlsx");
        fs::write(&empty, b"").unwrap();
        let outcome = load_workbook_sheet(&empty, 0);
        assert_eq!(
            outcome.result.err().map(|e| e.reason()),
            Some("File is empty".to_owned())
        );

        let missing = dir.join("missing.xlsx");
        let outcome = load_workbook_sheet(&missing, 0);
        assert!(outcome.result.is_err());
        assert!(!outcome.stamp.exists);

        // A valid workbook with an entirely blank sheet still opens.
        let blank = dir.join("blank.xlsx");
        write_fixture(&blank, |book| {
            let sheet = book.add_worksheet().set_name("Empty").unwrap();
            sheet.write(0, 0, "x").unwrap();
            sheet.write(1, 1, "y").unwrap();
            let second = book.add_worksheet().set_name("Blank").unwrap();
            let _ = second;
        });
        let outcome = load_workbook_sheet(&blank, 1);
        let (active, sheet) = outcome.result.expect("blank sheet should load");
        assert_eq!(active, 1);
        assert!(sheet.is_empty());
        assert_eq!(sheet.sheet_names.len(), 2);
        assert_eq!(sheet.used_cells, 0);

        fs::remove_dir_all(dir).unwrap();
    }

    /// Writes a multi-sheet launch fixture for manual UI verification:
    /// `cargo test -p omni-pane write_manual_launch_fixture -- --ignored`
    #[::core::prelude::v1::test]
    #[ignore]
    fn write_manual_launch_fixture() {
        let path = PathBuf::from("/tmp/omni-sheet-fixture.xlsx");
        write_fixture(&path, |book| {
            let small = book.add_worksheet().set_name("Summary").unwrap();
            small.write(0, 0, "Item").unwrap();
            small.write(0, 1, "Price").unwrap();
            small.write(0, 2, "When").unwrap();
            small.write(0, 3, "Ratio").unwrap();
            small.write(1, 0, "Widget").unwrap();
            small.write(1, 1, 9.5).unwrap();
            small
                .write_number_with_format(
                    1,
                    2,
                    45000.5,
                    &rust_xlsxwriter::Format::new().set_num_format("yyyy-mm-dd hh:mm:ss"),
                )
                .unwrap();
            small
                .write_formula(1, 3, rust_xlsxwriter::Formula::new("B2*2").set_result("19"))
                .unwrap();
            small.write(2, 0, "Gadget").unwrap();
            small.write(2, 1, 1234567.891).unwrap();
            small.write_boolean(2, 3, true).unwrap();

            let grid = book.add_worksheet().set_name("Grid").unwrap();
            for r in 0..200u32 {
                for c in 0..100u16 {
                    grid.write(r, c, (r * 100 + u32::from(c)) as i64).unwrap();
                }
            }

            let notes = book.add_worksheet().set_name("Notes").unwrap();
            notes.write(0, 0, "Only one cell").unwrap();
        });
        println!("fixture written to {}", path.display());

        // A workbook whose used-range box exceeds the display budget (corner
        // cells only, so the file stays tiny).
        write_fixture(&PathBuf::from("/tmp/omni-sheet-too-large.xlsx"), |book| {
            let huge = book.add_worksheet().set_name("Huge").unwrap();
            huge.write(0, 0, "corner").unwrap();
            huge.write(1_600, 1_300, "far").unwrap();
        });
        println!("oversized fixture written to /tmp/omni-sheet-too-large.xlsx");
    }

    /// A hand-built single-sheet workbook matching a real load: used for
    /// container-guard tests where a real fixture cannot be written from here
    /// (no legacy .xls writer exists).
    fn manual_loaded(container: WorkbookContainer) -> LoadedSheet {
        LoadedSheet {
            sheet_names: vec!["S".to_owned()],
            start: (0, 0),
            rows: 1,
            cols: 1,
            grid: vec![vec![SheetCell {
                text: "x".to_owned(),
                numeric: false,
                kind: CellKind::Text,
            }]],
            used_cells: 1,
            container,
            has_formulas: false,
            inventory: Inventory::default(),
            delimited: None,
            preview: false,
        }
    }

    #[::core::prelude::v1::test]
    fn save_refusal_prioritizes_reasons() {
        assert!(save_refusal(1, Path::new("a.xlsx"), WorkbookContainer::Xlsx, false).is_some());
        assert_eq!(
            save_refusal(1, Path::new("a.csv"), WorkbookContainer::Delimited, false),
            None
        );
        // Multi-sheet drops data — named first, ahead of everything else.
        let sheets = save_refusal(3, Path::new("a.xlsx"), WorkbookContainer::Xlsx, false).unwrap();
        assert!(sheets.contains("other 2 sheets"), "{sheets}");
        let one = save_refusal(2, Path::new("a.xlsx"), WorkbookContainer::Xlsx, false).unwrap();
        assert!(one.contains("other 1 sheet"), "{one}");
        // Legacy containers: rewrite would mislabel the file.
        let xlsm = save_refusal(1, Path::new("a.xlsm"), WorkbookContainer::Xlsx, false).unwrap();
        assert!(xlsm.contains(".xlsm"), "{xlsm}");
        let xls = save_refusal(1, Path::new("a.xls"), WorkbookContainer::Xlsx, false).unwrap();
        assert!(xls.contains(".xls"), "{xls}");
        let ods = save_refusal(1, Path::new("workbook"), WorkbookContainer::Ods, false).unwrap();
        assert!(ods.contains("OpenDocument"), "{ods}");
        let xlsb = save_refusal(1, Path::new("workbook"), WorkbookContainer::Xlsb, false).unwrap();
        assert!(xlsb.contains(".xlsb"), "{xlsb}");
        // Formulas replace with cached results — checked last.
        let formulas = save_refusal(1, Path::new("a.xlsx"), WorkbookContainer::Xlsx, true).unwrap();
        assert!(formulas.contains("formulas"), "{formulas}");
    }

    /// #421: the refusal priority order is pinned with all reasons present
    /// at once. Every entry point evaluates one path, so the order is the
    /// message: multi-sheet drop, then the .xls/.xlsm format rewrite, then
    /// the legacy/binary/OpenDocument container replacement, then formula
    /// loss, then the delimited destination check, then the styles/merges/
    /// objects fallback.
    #[::core::prelude::v1::test]
    fn save_refusal_priority_order_holds_with_every_reason_present() {
        // Multi-sheet drop outranks format rewrite, container replacement
        // and formula loss together.
        let all = save_refusal(2, Path::new("a.xlsm"), WorkbookContainer::Ods, true).unwrap();
        assert!(all.contains("other 1 sheet"), "{all}");
        // Format rewrite outranks container replacement and formula loss.
        let ext = save_refusal(1, Path::new("a.xls"), WorkbookContainer::Xlsb, true).unwrap();
        assert!(ext.contains(".xls") && !ext.contains("legacy"), "{ext}");
        // Container replacement outranks formula loss (no extension to
        // trigger the rewrite guard).
        let container = save_refusal(1, Path::new("book"), WorkbookContainer::Ods, true).unwrap();
        assert!(container.contains("OpenDocument"), "{container}");
        let container = save_refusal(1, Path::new("book"), WorkbookContainer::Xls, true).unwrap();
        assert!(container.contains("legacy .xls"), "{container}");
        // Formula loss outranks the delimited destination check: a
        // non-CSV/TSV destination carrying formulas reports the formulas.
        let formulas_first =
            save_refusal(1, Path::new("a.txt"), WorkbookContainer::Delimited, true).unwrap();
        assert!(formulas_first.contains("formulas"), "{formulas_first}");
        // The destination check is what a delimited save hits without a
        // formula conflict.
        let delimited =
            save_refusal(1, Path::new("a.txt"), WorkbookContainer::Delimited, false).unwrap();
        assert!(delimited.contains("CSV or TSV"), "{delimited}");
        // And the styles/merges/objects fallback is what remains for an
        // editable xlsx container.
        let styles = save_refusal(1, Path::new("a.xlsx"), WorkbookContainer::Xlsx, false).unwrap();
        assert!(styles.contains("styles, merges or objects"), "{styles}");
    }

    #[::core::prelude::v1::test]
    fn save_refuses_multi_sheet_and_leaves_the_file_byte_identical() {
        let dir =
            std::env::temp_dir().join(format!("omni-xlsx-refuse-multi-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("book.xlsx");
        write_fixture(&path, |book| {
            let first = book.add_worksheet().set_name("Data").unwrap();
            first.write(0, 0, "kept").unwrap();
            let second = book.add_worksheet().set_name("Grid").unwrap();
            second.write(0, 0, "also kept").unwrap();
        });
        let bytes_before = fs::read(&path).unwrap();
        let outcome = load_workbook_sheet(&path, 0);
        let (_, loaded) = outcome.result.expect("load");
        assert_eq!(loaded.sheet_names.len(), 2);

        let failure = perform_save(&path, &loaded, &omni_core::sheet_edit::SheetEdits::new(), 0)
            .expect_err("multi-sheet save must be refused");
        match failure {
            SaveFailure::Refused(reason) => assert!(reason.contains("sheet"), "{reason}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes_before,
            "a refused save must not touch the file"
        );
        assert!(
            !dir.read_dir().unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp")),
            "a refusal must not write even a temp file"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn save_refuses_xlsm_xls_and_legacy_container_targets() {
        let dir = std::env::temp_dir().join(format!("omni-xlsx-refuse-ext-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        // A real single-sheet workbook under an .xlsm name: the extension
        // guard fires before any bytes are read.
        let xlsm = dir.join("book.xlsm");
        write_fixture(&xlsm, |book| {
            let sheet = book.add_worksheet().set_name("Data").unwrap();
            sheet.write(0, 0, "cell").unwrap();
        });
        let xlsm_bytes = fs::read(&xlsm).unwrap();
        let (_, loaded) = load_workbook_sheet(&xlsm, 0)
            .result
            .expect("xlsm loads via xlsx reader");
        match perform_save(&xlsm, &loaded, &omni_core::sheet_edit::SheetEdits::new(), 0) {
            Err(SaveFailure::Refused(reason)) => assert!(reason.contains(".xlsm"), "{reason}"),
            other => panic!("expected .xlsm refusal, got {other:?}"),
        }
        assert_eq!(fs::read(&xlsm).unwrap(), xlsm_bytes);

        // .xls target with a parsed-container sheet: refused by extension.
        let xls = dir.join("legacy.xls");
        fs::write(&xls, b"legacy binary workbook").unwrap();
        let xls_bytes = fs::read(&xls).unwrap();
        let loaded = manual_loaded(WorkbookContainer::Xlsx);
        match perform_save(&xls, &loaded, &omni_core::sheet_edit::SheetEdits::new(), 0) {
            Err(SaveFailure::Refused(reason)) => assert!(reason.contains(".xls"), "{reason}"),
            other => panic!("expected .xls refusal, got {other:?}"),
        }
        assert_eq!(fs::read(&xls).unwrap(), xls_bytes);

        // Extensionless targets whose parsed container is not xlsx-family:
        // a rewrite would mislabel the content.
        for (container, marker) in [
            (WorkbookContainer::Xls, "legacy .xls"),
            (WorkbookContainer::Xlsb, ".xlsb"),
            (WorkbookContainer::Ods, "OpenDocument"),
        ] {
            let path = dir.join("containerless");
            let loaded = manual_loaded(container);
            match perform_save(&path, &loaded, &omni_core::sheet_edit::SheetEdits::new(), 0) {
                Err(SaveFailure::Refused(reason)) => {
                    assert!(reason.contains(marker), "{reason} must mention {marker}")
                }
                other => panic!("expected refusal for {marker}, got {other:?}"),
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn load_flags_formulas_and_save_refuses_to_replace_them() {
        let dir = std::env::temp_dir().join(format!("omni-xlsx-formulas-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("formulas.xlsx");
        write_fixture(&path, |book| {
            let sheet = book.add_worksheet().set_name("Data").unwrap();
            sheet.write(0, 0, "plain").unwrap();
            sheet
                .write_formula(1, 0, rust_xlsxwriter::Formula::new("1+1").set_result("2"))
                .unwrap();
        });
        let bytes_before = fs::read(&path).unwrap();
        let (_, loaded) = load_workbook_sheet(&path, 0).result.expect("load");
        // calamine 0.29 formula access: the loader pins the verdict itself.
        assert!(
            loaded.has_formulas,
            "single sheet with a formula must flag it"
        );

        match perform_save(&path, &loaded, &omni_core::sheet_edit::SheetEdits::new(), 0) {
            Err(SaveFailure::Refused(reason)) => {
                assert!(reason.contains("formulas"), "{reason}")
            }
            other => panic!("expected formula refusal, got {other:?}"),
        }
        assert_eq!(fs::read(&path).unwrap(), bytes_before);

        // Even a formula-free workbook may contain unsupported parts.
        let clean = dir.join("clean.xlsx");
        write_fixture(&clean, |book| {
            let sheet = book.add_worksheet().set_name("Data").unwrap();
            sheet.write(0, 0, "plain").unwrap();
        });
        let (_, loaded) = load_workbook_sheet(&clean, 0).result.expect("load");
        assert!(!loaded.has_formulas);
        perform_save(
            &clean,
            &loaded,
            &omni_core::sheet_edit::SheetEdits::new(),
            0,
        )
        .expect_err("formula-free workbooks are still export only");
        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn csv_saves_stay_text_and_apply_edits_verbatim() {
        let dir = std::env::temp_dir().join(format!("omni-xlsx-csv-save-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("exports.csv");
        fs::write(&path, "Name,Qty\nWidget,4\n").unwrap();
        let (_, loaded) = load_workbook_sheet(&path, 0).result.expect("load");
        assert_eq!(loaded.container, WorkbookContainer::Delimited);

        let mut edits = omni_core::sheet_edit::SheetEdits::new();
        assert!(edits.set_cell(0, 1, 1, "4", "00123".to_owned()));
        perform_save(&path, &loaded, &edits, 0).expect("csv save");

        let saved = fs::read_to_string(&path).unwrap();
        // Delimited text is written verbatim — no numeric coercion.
        assert_eq!(saved, "Name,Qty\nWidget,00123\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn save_and_tsv_agree_before_after_and_across_conflict() {
        let dir = std::env::temp_dir().join(format!("omni-sheet-fidelity-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("data.csv");
        let original = "\u{feff}Id;Text;Tag\r\n00123;\"first\nsecond\"\r\nend";
        fs::write(&path, original).unwrap();
        let (_, sheet) = load_workbook_sheet(&path, 0).result.unwrap();
        let mut edits = SheetEdits::new();
        edits.set_cell(0, 1, 1, "first\nsecond", "x\ty\nz".into());
        let copy =
            |edits: &SheetEdits| selection_tsv(&[1], 0..2, |r, c| sheet.value(edits, 0, r, c));
        assert_eq!(copy(&edits), "00123\t\"x\ty\nz\"");
        let saved = serialize_save(&path, &sheet, &edits, 0).unwrap();
        assert_eq!(
            String::from_utf8(saved.clone()).unwrap(),
            "\u{feff}Id;Text;Tag\r\n00123;\"x\ty\nz\"\r\nend"
        );
        crate::save_flow::publish_bytes(&path, saved.clone(), Some(Stamp::read(&path)), None)
            .unwrap();
        edits.clear_dirty();
        assert_eq!(copy(&edits), "00123\t\"x\ty\nz\"");
        edits.undo();
        let before_external = Stamp::read(&path);
        fs::write(&path, b"external").unwrap();
        assert!(
            crate::save_flow::publish_bytes(&path, saved, Some(before_external), None).is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"external");
        assert!(edits.is_dirty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn an_ods_workbook_opens_read_only_and_its_ods_export_reopens() {
        use omni_core::ods_write::{Cell, Sheet, write};
        let dir = std::env::temp_dir().join(format!("omni-ods-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.ods");
        let bytes = write(&[Sheet {
            name: "Data".into(),
            rows: vec![vec![Cell::Text("007".into()), Cell::Number(2.0)]],
        }])
        .unwrap();
        std::fs::write(&path, bytes).unwrap();
        let (_, sheet) = load_workbook_sheet(&path, 0).result.ok().unwrap();
        let edits = SheetEdits::new();
        let data = ExportData {
            sheet: &sheet,
            edits: &edits,
            index: 0,
            rows: &[0],
            cols: 0..2,
            header: false,
        };
        assert_eq!(data.value(0, 0), "007");
        let refusal = sheet.refusal(&path).unwrap();
        assert!(refusal.contains("OpenDocument"), "{refusal}");
        let options = Export {
            format: Format::Ods,
            ..Export::default()
        };
        let bytes = data.encode(options, false).unwrap();
        let out = publish_export(&path, 0, Format::Ods, &bytes).unwrap();
        let (_, again) = load_workbook_sheet(&out, 0).result.ok().unwrap();
        assert_eq!(again.sheet_names, ["Data"]);
        assert_eq!(again.grid[0][1].text, "2");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn styled_merges_are_export_only_and_named_ranges_are_visible() {
        let dir = std::env::temp_dir().join(format!("omni-sheet-merge-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rich.xlsx");
        write_fixture(&path, |book| {
            let sheet = book.add_worksheet().set_name("Data").unwrap();
            sheet
                .merge_range(
                    3,
                    2,
                    3,
                    4,
                    "Title",
                    &rust_xlsxwriter::Format::new().set_bold(),
                )
                .unwrap();
            sheet.write_number(4, 2, 1.23456789).unwrap();
            book.define_name("Heading", "=Data!$C$4").unwrap();
        });
        let original = fs::read(&path).unwrap();
        let (_, sheet) = load_workbook_sheet(&path, 0).result.unwrap();
        assert_eq!(sheet.inventory.merges.as_ref().unwrap()[0].start, (3, 2));
        assert!(sheet.inventory.names.iter().any(|n| n.contains("Heading")));
        let mut edits = SheetEdits::new();
        edits.set_cell(0, 0, 0, "Title", "00123".into());
        assert!(perform_save(&path, &sheet, &edits, 0).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        let data = ExportData {
            sheet: &sheet,
            edits: &edits,
            index: 0,
            rows: &[0, 1],
            cols: 0..1,
            header: false,
        };
        let bytes = data
            .encode(
                Export {
                    format: Format::Xlsx,
                    ..Default::default()
                },
                false,
            )
            .unwrap();
        let out = publish_export(&path, 0, Format::Xlsx, &bytes).unwrap();
        let second = publish_export(&path, 0, Format::Xlsx, &bytes).unwrap();
        assert_ne!(out, second);
        let mut book = open_workbook_auto(&out).unwrap();
        let values = book.worksheet_range_at(0).unwrap().unwrap();
        assert_eq!(values.get((0, 0)), Some(&Data::String("00123".into())));
        assert_eq!(values.get((1, 0)), Some(&Data::Float(1.23456789)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn formula_inspection_uses_absolute_coordinates_on_hidden_sheet() {
        let dir = std::env::temp_dir().join(format!("omni-sheet-hidden-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hidden.xlsx");
        write_fixture(&path, |book| {
            book.add_worksheet().write(0, 0, "Data").unwrap();
            let hidden = book
                .add_worksheet()
                .set_name("Hidden")
                .unwrap()
                .set_hidden(true);
            hidden.write(1, 1, "ID").unwrap();
            hidden
                .write_formula(3, 2, rust_xlsxwriter::Formula::new("=2+3").set_result("5"))
                .unwrap();
        });
        let (_, sheet) = load_workbook_sheet(&path, 1).result.unwrap();
        assert_eq!(sheet.formula(2, 1), Some("=2+3"));
        assert_eq!(sheet.inventory.hidden, ["Hidden"]);
        assert_eq!(sheet.cell((3, 2)).text, "5");
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn json_headers_nulls_and_escaped_table_output() {
        let mut sheet = manual_loaded(WorkbookContainer::Delimited);
        sheet.grid = grid_from(&[
            &["id", "id", "id_2"],
            &["00123", "", "<x>|"],
            &["02", "a", "b"],
        ]);
        let edits = SheetEdits::new();
        let data = ExportData {
            sheet: &sheet,
            edits: &edits,
            index: 0,
            rows: &[2, 1],
            cols: 0..3,
            header: true,
        };
        let encode = |format| {
            String::from_utf8(
                data.encode(
                    Export {
                        format,
                        nulls: true,
                        ..Default::default()
                    },
                    false,
                )
                .unwrap(),
            )
            .unwrap()
        };
        let json: serde_json::Value = serde_json::from_str(&encode(Format::Json)).unwrap();
        assert_eq!(json[0]["id"], "02");
        assert_eq!(
            json[1],
            serde_json::json!({"id":"00123","id_2":null,"id_2_2":"<x>|"})
        );
        assert_eq!(encode(Format::Jsonl).lines().count(), 2);

        // Workbook cells keep their type; a number stored as text stays text.
        let mut typed = manual_loaded(WorkbookContainer::Xlsx);
        typed.grid = grid_from(&[&["n", "f", "b"], &["4", "0.5", "TRUE"]]);
        typed.grid[1][0].kind = CellKind::Number(4.0);
        typed.grid[1][1].kind = CellKind::Number(0.5);
        typed.grid[1][2].kind = CellKind::Bool(true);
        let typed = ExportData {
            sheet: &typed,
            edits: &edits,
            index: 0,
            rows: &[1],
            cols: 0..3,
            header: true,
        };
        let json = |all_text| {
            let options = Export {
                format: Format::Json,
                all_text,
                ..Default::default()
            };
            serde_json::from_slice::<serde_json::Value>(&typed.encode(options, false).unwrap())
                .unwrap()
        };
        assert_eq!(json(false), serde_json::json!([{"n":4,"f":0.5,"b":true}]));
        assert_eq!(
            json(true),
            serde_json::json!([{"n":"4","f":"0.5","b":"TRUE"}])
        );
        assert!(encode(Format::Html).contains("&lt;x&gt;"));
        assert!(encode(Format::Markdown).contains("&lt;x&gt;\\|"));
        assert_eq!(encode(Format::Csv), "02,a,b\n00123,,<x>|\n");
    }
}

#[cfg(test)]
mod perf;
