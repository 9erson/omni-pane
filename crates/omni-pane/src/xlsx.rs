use super::{Command, name};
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
    button::Button,
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
};
use omni_core::{MediaState, Resource, viewer::spreadsheet_format_from_extension};
use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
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

type FileStamp = Option<(SystemTime, u64)>;

fn shared_stamp(stamp: FileStamp) -> crate::file_watch::Stamp {
    crate::file_watch::Stamp::from_tuple(stamp)
}
/// Absolute sheet cell coordinates, `(row, col)`, zero-based.
type CellRef = (u32, u32);

/// Number formats synthesized on save for untouched datetime cells: the
/// Excel serial value is preserved exactly and the format mirrors what the
/// viewer rendered, so the cell reads back the same on disk and in-app.
const DATE_NUM_FORMAT: &str = "yyyy-mm-dd";
const DATETIME_NUM_FORMAT: &str = "yyyy-mm-dd hh:mm:ss";
const DURATION_NUM_FORMAT: &str = "[h]:mm:ss";

/// The loaded cell's original type from calamine, so saves can write back the
/// same kind instead of re-guessing from a parse attempt.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CellKind {
    Blank,
    /// Loaded numeric value (`Data::Int`/`Data::Float`).
    Number(f64),
    /// Loaded string: saved verbatim, never re-parsed ("00123" survives).
    Text,
    Bool(bool),
    /// Excel serial plus the display num format matching the rendered text.
    Serial(f64, &'static str),
    /// Loaded error cell: saved as its rendered text.
    Error,
}

/// A materialized display cell: pre-rendered text plus numeric alignment.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SheetCell {
    pub text: String,
    pub numeric: bool,
    pub kind: CellKind,
}

impl SheetCell {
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

/// Parsed workbook state for the active sheet, held per open tab until the next
/// parse replaces it.
#[derive(Debug)]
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
    pub container: WorkbookContainer,
    /// True when the (single-sheet) workbook holds formulas: a rewrite would
    /// replace them with their cached results.
    pub has_formulas: bool,
}

impl LoadedSheet {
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
    stamp: FileStamp,
    file_size: u64,
    result: Result<(u32, Arc<LoadedSheet>), LoadError>,
}

use crate::viewer::px_f64;

fn short_error(raw: &str) -> String {
    crate::file_watch::short_error(raw, "Unable to open spreadsheet")
}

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

/// Integer-ish numbers drop the trailing `.0`; fractions keep up to 6 decimals.
fn trim_number(value: f64) -> String {
    if !value.is_finite() {
        return "#NUM!".to_owned();
    }
    if value == value.trunc() && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    let mut text = format!("{value:.6}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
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

/// Cached cell values as calamine returns them (formula results, never
/// recalculated). Numbers render right-aligned; `None` for blank cells. The
/// loaded `Data` variant is kept in `kind` for type-faithful saves.
fn format_value(value: &Data) -> Option<SheetCell> {
    let (text, numeric, kind) = match value {
        Data::Empty => return None,
        Data::Int(i) => (i.to_string(), true, CellKind::Number(*i as f64)),
        Data::Float(f) => (trim_number(*f), true, CellKind::Number(*f)),
        Data::String(s) => (s.clone(), false, CellKind::Text),
        Data::Bool(b) => (
            if *b { "TRUE" } else { "FALSE" }.to_owned(),
            false,
            CellKind::Bool(*b),
        ),
        Data::DateTime(dt) if dt.is_duration() => (
            format_duration(dt.as_f64()),
            true,
            CellKind::Serial(dt.as_f64(), DURATION_NUM_FORMAT),
        ),
        Data::DateTime(dt) => match dt.as_datetime() {
            Some(ndt) => {
                let num_format = if ndt.hour() == 0 && ndt.minute() == 0 && ndt.second() == 0 {
                    DATE_NUM_FORMAT
                } else {
                    DATETIME_NUM_FORMAT
                };
                (
                    format_datetime_parts(
                        ndt.year(),
                        ndt.month(),
                        ndt.day(),
                        ndt.hour(),
                        ndt.minute(),
                        ndt.second(),
                    ),
                    false,
                    CellKind::Serial(dt.as_f64(), num_format),
                )
            }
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

/// Selection copied as TSV: rows separated by `\n`, cells by `\t`, using the
/// rendered text. `bounds` clips the selection to the used range.
fn selection_tsv(grid: &[Vec<SheetCell>], rows: Range<usize>, cols: Range<usize>) -> String {
    grid[rows.clone()]
        .iter()
        .map(|row| {
            row[cols.clone()]
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn load_workbook_sheet(path: &Path, requested_sheet: u32) -> LoadOutcome {
    let fail = |stamp: FileStamp, size: u64, reason: String| LoadOutcome {
        stamp,
        file_size: size,
        result: Err(LoadError::Failed(reason)),
    };
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) => return fail(None, 0, short_error(&err.to_string())),
    };
    if !meta.is_file() {
        return fail(None, 0, "Not a regular file".to_owned());
    }
    let file_size = meta.len();
    let stamp = meta.modified().ok().map(|m| (m, file_size));
    if file_size == 0 {
        return fail(stamp, file_size, "File is empty".to_owned());
    }

    // Delimited text (CSV/TSV) parses through the core delimiter parser
    // into a single sheet named after the file.
    if matches!(
        omni_core::viewer::spreadsheet_format_from_extension(path),
        Some("CSV") | Some("TSV")
    ) {
        return load_delimited_sheet(path, stamp, file_size, requested_sheet);
    }

    let mut workbook = match open_workbook_auto(path) {
        Ok(workbook) => workbook,
        Err(err) => {
            let reason = short_error(&err.to_string());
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
        Some(Err(err)) => return fail(stamp, file_size, short_error(&err.to_string())),
        None => return fail(stamp, file_size, "Worksheet not found".to_owned()),
    };

    let (start, rows, cols) = match (range.start(), range.end()) {
        (Some(start), Some(end)) => (start, end.0 - start.0 + 1, end.1 - start.1 + 1),
        // No used range: an entirely empty sheet still opens with zero cells.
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

    // Formula scan only matters for single-sheet workbooks — the only shape a
    // lossless rewrite could even attempt. Multi-sheet workbooks are refused
    // at save time regardless, so skip the second XML pass for them. An
    // unreadable formula sheet refuses saves too: never risk replacing
    // unknown formulas with their cached results.
    let has_formulas = if sheet_names.len() == 1 {
        match workbook.worksheet_formula(&sheet_names[active_sheet as usize]) {
            Ok(formulas) => formulas.used_cells().next().is_some(),
            Err(_) => true,
        }
    } else {
        false
    };

    let mut grid = Vec::with_capacity(rows as usize);
    let mut used_cells = 0u64;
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
            }),
        )),
    }
}

/// Parse a delimited-text file into a single-sheet grid. The stale sheet
/// index clamps to the one sheet; the cell cap yields the workbook path's
/// same too-large outcome.
fn load_delimited_sheet(
    path: &Path,
    stamp: FileStamp,
    file_size: u64,
    _requested_sheet: u32,
) -> LoadOutcome {
    let fail = |reason: String| LoadOutcome {
        stamp,
        file_size,
        result: Err(LoadError::Failed(reason)),
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => return fail(short_error(&err.to_string())),
    };
    match omni_core::csv::parse(&text, MAX_SHEET_CELLS) {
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
            for r in &table.rows {
                let mut row = Vec::with_capacity(r.len());
                for cell in r {
                    if !cell.is_empty() {
                        used_cells += 1;
                    }
                    let numeric_value = cell.parse::<f64>().ok().filter(|value| value.is_finite());
                    row.push(SheetCell {
                        text: cell.clone(),
                        numeric: numeric_value.is_some(),
                        kind: numeric_value
                            .map(CellKind::Number)
                            .unwrap_or(CellKind::Text),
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

pub struct SheetView {
    path: PathBuf,
    sheet: u32,
    zoom: omni_core::ZoomState,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    viewport_bounds: Bounds<Pixels>,
    scroll_offset: Point<Pixels>,
    loaded: Option<Arc<LoadedSheet>>,
    probed: bool,
    error: Option<String>,
    watch: crate::file_watch::FileWatch,
    file_size: u64,
    /// Selection as `(anchor, head)` in absolute sheet coordinates.
    selection: Option<(CellRef, CellRef)>,
    drag_last: Option<CellRef>,
    editing: bool,
    edits: omni_core::sheet_edit::SheetEdits,
    edit_input: gpui::Entity<gpui_component::input::InputState>,
    save_status: Option<String>,
    /// The owning tab's dispatch path: activation-before-dispatch on this
    /// tab, so surface menus act on their own tab in background panes.
    pub(crate) workspace_run: Option<Arc<dyn Fn(Command, &mut Window, &mut App)>>,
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
        let watch = crate::file_watch::FileWatch::for_path(path.clone());
        let edit_input = cx.new(|cx| gpui_component::input::InputState::new(window, cx));
        let mut this = Self {
            path,
            sheet,
            zoom,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            viewport_bounds: Bounds::default(),
            scroll_offset: Point::default(),
            loaded: None,
            probed: false,
            error: None,
            watch,
            file_size: 0,
            selection: None,
            drag_last: None,
            editing: false,
            edits: omni_core::sheet_edit::SheetEdits::new(),
            edit_input,
            save_status: None,
            workspace_run: Some(on_command),
        };
        this.reload(window, cx);
        crate::file_watch::poll_loop(window, cx);
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.watch.set_path(self.path.clone());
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
        event: &gpui::ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::viewer::apply_doc_scroll_zoom(&mut self.zoom, event) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn footer_selection(&self) -> Option<String> {
        let (a, b) = self.selection?;
        let start = format!("{}{}", column_label(a.1.min(b.1)), a.0.min(b.0) + 1);
        Some(if a == b {
            start
        } else {
            format!("{start}:{}{}", column_label(a.1.max(b.1)), a.0.max(b.0) + 1)
        })
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.error.as_deref()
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
            file_size: self.file_size,
            has_size: (self.loaded.is_some() || !self.probed || self.error.is_some())
                && (self.file_size > 0 || self.error.is_none()),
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
            rows.push(("Cells".into(), format!("{}", loaded.used_cells)));
        } else if self.probed && self.error.is_none() {
            return rows;
        }
        if self.file_size > 0 || self.error.is_none() {
            rows.push((
                "Size".into(),
                omni_core::tab_footer::format_bytes_verbose(self.file_size),
            ));
        }
        rows
    }

    /// The spreadsheet viewer's own command surface, matched exhaustively
    /// over its sub-enum — no wildcard fallthrough over foreign viewer
    /// verbs.
    pub fn apply_sheet_command(
        &mut self,
        cmd: crate::viewer_commands::SheetCommand,
        cx: &mut Context<Self>,
    ) {
        use crate::viewer_commands::SheetCommand;
        match cmd {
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
                if self.selection.take().is_some() {
                    cx.notify();
                }
            }
            SheetCommand::ToggleEdit => {
                self.editing = !self.editing;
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
        }
    }

    fn apply_inline_edit(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.as_ref() else {
            return;
        };
        let target = self.selection.map(|(_, head)| head).unwrap_or(loaded.start);
        let rel_r = target.0.saturating_sub(loaded.start.0) as usize;
        let rel_c = target.1.saturating_sub(loaded.start.1) as usize;
        let baseline = loaded
            .grid
            .get(rel_r)
            .and_then(|r| r.get(rel_c))
            .map(|c| c.text.as_str())
            .unwrap_or("");
        let value = self.edit_input.read(cx).value().to_string();
        if self
            .edits
            .set_cell(self.sheet as usize, rel_r, rel_c, baseline, value)
        {
            self.save_status = Some("Unsaved changes".into());
            cx.notify();
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.edits.is_dirty()
    }

    /// True while the spreadsheet shows its editable grid (View|Edit toolbar
    /// segment and Save button reflect this).
    pub fn is_editing(&self) -> bool {
        self.editing
    }

    pub fn save_edits(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        let Some(loaded) = self.loaded.clone() else {
            return gpui::Task::ready(Ok(()));
        };
        let path = self.path.clone();
        let expected = self.watch.loaded();
        let snapshot = self.edits.clone();
        let sheet = self.sheet;
        let work_edits = self.edits.clone();
        let work = cx.background_executor().spawn(async move {
            crate::file_watch::check_save_conflict(&path, expected)
                .map_err(|err| SaveFailure::Io(anyhow::anyhow!(err)))?;
            perform_save(&path, &loaded, &work_edits, sheet)?;
            Ok::<_, SaveFailure>(crate::file_watch::Stamp::read(&path))
        });
        cx.spawn(async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| match &result {
                Ok(stamp) => {
                    this.watch.observe(*stamp);
                    this.file_size = stamp.len;
                    if this.edits == snapshot {
                        this.edits.clear_dirty();
                    }
                    this.save_status = Some("Saved".into());
                    cx.notify();
                }
                Err(failure) => {
                    match failure {
                        SaveFailure::Refused(reason) => {
                            omni_core::observability::warn(
                                "omni_pane::xlsx",
                                "save_refused",
                                reason.clone(),
                                Some(serde_json::json!({
                                    "path": this.path.display().to_string()
                                })),
                            );
                        }
                        SaveFailure::Io(err) => {
                            omni_core::observability::error(
                                "omni_pane::xlsx",
                                "save_error",
                                format!("Failed to save spreadsheet: {err}"),
                                Some(serde_json::json!({
                                    "path": this.path.display().to_string()
                                })),
                            );
                        }
                    }
                    this.save_status = Some(failure.message());
                    cx.notify();
                }
            });
            result.map(|_| ()).map_err(|failure| failure.message())
        })
    }
}

/// Why a save could not complete. Refusals keep the file byte-identical and
/// surface their reason as the pill text verbatim.
#[derive(Debug)]
enum SaveFailure {
    Refused(String),
    Io(anyhow::Error),
}

impl SaveFailure {
    fn message(&self) -> String {
        match self {
            Self::Refused(reason) => reason.clone(),
            Self::Io(err) => format!("Save failed: {err}"),
        }
    }
}

/// One per-cell save decision. `text` always carries the effective display
/// text (used verbatim by text actions and by delimited-text saves).
#[derive(Clone, Debug, PartialEq)]
struct SaveCell {
    text: String,
    action: SaveAction,
}

#[derive(Clone, Debug, PartialEq)]
enum SaveAction {
    /// Empty stays empty: the cell is not written at all.
    Skip,
    Number(f64),
    /// Write the effective text verbatim.
    Text,
    Bool(bool),
    /// Untouched datetime/duration cell: exact serial plus a display format
    /// mirroring what the viewer rendered.
    Serial(f64, &'static str),
}

/// Derive the write action from the LOADED cell's type, never from a parse
/// attempt: a cell that loaded as text stays text verbatim ("00123"
/// survives), a numeric cell re-parses the edited text, an untouched
/// datetime keeps its serial and display format, empty stays empty.
fn save_action(kind: CellKind, baseline: &str, effective: &str) -> SaveAction {
    if effective.is_empty() {
        return SaveAction::Skip;
    }
    let numeric = || {
        effective
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(SaveAction::Number)
    };
    match kind {
        CellKind::Text | CellKind::Error => SaveAction::Text,
        CellKind::Blank | CellKind::Number(_) => numeric().unwrap_or(SaveAction::Text),
        CellKind::Bool(_) => {
            if effective.eq_ignore_ascii_case("true") {
                SaveAction::Bool(true)
            } else if effective.eq_ignore_ascii_case("false") {
                SaveAction::Bool(false)
            } else {
                numeric().unwrap_or(SaveAction::Text)
            }
        }
        CellKind::Serial(serial, num_format) => {
            if effective == baseline {
                SaveAction::Serial(serial, num_format)
            } else {
                numeric().unwrap_or(SaveAction::Text)
            }
        }
    }
}

/// Build the save grid from the loaded sheet plus the live edit overrides.
fn save_cells_from(
    loaded: &LoadedSheet,
    edits: &omni_core::sheet_edit::SheetEdits,
    sheet: u32,
) -> Vec<Vec<SaveCell>> {
    loaded
        .grid
        .iter()
        .enumerate()
        .map(|(r, row)| {
            row.iter()
                .enumerate()
                .map(|(c, cell)| {
                    let effective = edits.cell_value(sheet as usize, r, c, &cell.text);
                    SaveCell {
                        text: effective.to_owned(),
                        action: save_action(cell.kind, &cell.text, effective),
                    }
                })
                .collect()
        })
        .collect()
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
        return Some(format!("Saving rewrites .{ext} as plain .xlsx"));
    }
    match container {
        WorkbookContainer::Xlsx | WorkbookContainer::Delimited => {}
        WorkbookContainer::Xls => {
            return Some("Saving rewrites this legacy .xls workbook as plain .xlsx".into());
        }
        WorkbookContainer::Xlsb => {
            return Some("Saving rewrites this .xlsb workbook as plain .xlsx".into());
        }
        WorkbookContainer::Ods => {
            return Some("Saving rewrites this OpenDocument spreadsheet as plain .xlsx".into());
        }
    }
    if has_formulas {
        return Some("Saving would replace formulas with their last results".into());
    }
    None
}

/// Everything the atomic write needs, gathered before spawning.
struct SaveSpec<'a> {
    path: &'a Path,
    sheet_name: &'a str,
    cells: &'a [Vec<SaveCell>],
    sheet_count: usize,
    container: WorkbookContainer,
    has_formulas: bool,
    start: CellRef,
}

/// The full save: guard, type-faithful encoding, atomic rename. Free-standing
/// so tests exercise it without GPUI.
fn perform_save(
    path: &Path,
    loaded: &LoadedSheet,
    edits: &omni_core::sheet_edit::SheetEdits,
    sheet: u32,
) -> Result<(), SaveFailure> {
    let cells = save_cells_from(loaded, edits, sheet);
    let spec = SaveSpec {
        path,
        sheet_name: loaded
            .sheet_names
            .get(sheet as usize)
            .map(String::as_str)
            .unwrap_or("Sheet1"),
        cells: &cells,
        sheet_count: loaded.sheet_names.len(),
        container: loaded.container,
        has_formulas: loaded.has_formulas,
        start: loaded.start,
    };
    save_sheet_atomic(&spec)
}

/// Unique per-invocation temp name beside the target (pid + serial, like
/// `omni_core::store::save_text`), created exclusive so double-activate saves
/// can never interleave through a shared fixed name.
fn save_temp_sibling(path: &Path) -> PathBuf {
    static SAVE_TEMP_SERIAL: AtomicU64 = AtomicU64::new(0);
    path.with_file_name(format!(
        ".omni-sheet-{}-{}.tmp",
        std::process::id(),
        SAVE_TEMP_SERIAL.fetch_add(1, Ordering::Relaxed)
    ))
}

fn save_sheet_atomic(spec: &SaveSpec) -> Result<(), SaveFailure> {
    if let Some(reason) = save_refusal(
        spec.sheet_count,
        spec.path,
        spec.container,
        spec.has_formulas,
    ) {
        return Err(SaveFailure::Refused(reason));
    }
    let ext = spec
        .path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let tmp = save_temp_sibling(spec.path);
    let write_res = match ext.as_str() {
        "csv" | "tsv" => {
            let rows: Vec<Vec<String>> = spec
                .cells
                .iter()
                .map(|row| row.iter().map(|cell| cell.text.clone()).collect())
                .collect();
            let delimiter = if ext == "csv" { ',' } else { '\t' };
            let content = omni_core::csv::serialize_delimited(&rows, delimiter);
            write_temp_exclusive(&tmp, content.as_bytes()).map_err(SaveFailure::Io)
        }
        _ => write_xlsx_sheet(spec, &tmp).map_err(SaveFailure::Io),
    };
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, spec.path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        SaveFailure::Io(err.into())
    })
}

fn write_temp_exclusive(tmp: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)?;
    out.write_all(bytes)?;
    out.sync_all()?;
    Ok(())
}

fn write_xlsx_sheet(spec: &SaveSpec, tmp: &Path) -> anyhow::Result<()> {
    let mut book = rust_xlsxwriter::Workbook::new();
    let ws = book.add_worksheet().set_name(spec.sheet_name)?;
    for (r, row) in spec.cells.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            let row = spec.start.0 + r as u32;
            let col = (spec.start.1 + c as u32) as u16;
            match cell.action {
                SaveAction::Skip => {}
                SaveAction::Number(n) => {
                    ws.write_number(row, col, n)?;
                }
                SaveAction::Bool(b) => {
                    ws.write_boolean(row, col, b)?;
                }
                SaveAction::Serial(serial, num_format) => {
                    ws.write_number_with_format(
                        row,
                        col,
                        serial,
                        &rust_xlsxwriter::Format::new().set_num_format(num_format),
                    )?;
                }
                SaveAction::Text => {
                    ws.write_string(row, col, &cell.text)?;
                }
            }
        }
    }
    book.save(tmp)?;
    Ok(())
}

impl SheetView {
    fn first_cell(&self) -> Option<CellRef> {
        let sheet = self.loaded.as_ref()?;
        (!sheet.is_empty()).then_some(sheet.start)
    }

    fn clamp_cell(&self, cell: CellRef) -> Option<CellRef> {
        let sheet = self.loaded.as_ref()?;
        if sheet.is_empty() {
            return None;
        }
        let last_row = sheet.start.0 + sheet.rows - 1;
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
        let Some((anchor, head)) = self.selection else {
            return;
        };
        let Some(sheet) = self.loaded.as_ref() else {
            return;
        };
        let bounds = |a: u32, b: u32| -> std::ops::Range<usize> {
            let lo = a.min(b) as usize;
            let hi = a.max(b) as usize;
            lo..hi + 1
        };
        let sheet_rows = bounds(anchor.0, head.0);
        let sheet_cols = bounds(anchor.1, head.1);
        // Clip to the used range relative grid.
        let rel_rows = sheet_rows.start.saturating_sub(sheet.start.0 as usize)
            ..sheet_rows.end.saturating_sub(sheet.start.0 as usize);
        let rel_cols = sheet_cols.start.saturating_sub(sheet.start.1 as usize)
            ..sheet_cols.end.saturating_sub(sheet.start.1 as usize);
        let text = selection_tsv(&sheet.grid, rel_rows, rel_cols);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch.bump();
        let generation = self.watch.generation();
        self.probed = false;
        self.error = None;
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
        let work = cx
            .background_executor()
            .spawn(async move { load_workbook_sheet(&path, requested) });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.watch.fresh(generation) {
                    return;
                }
                this.watch.observe(shared_stamp(outcome.stamp));
                this.file_size = outcome.file_size;
                this.probed = true;
                match outcome.result {
                    Ok((active_sheet, sheet_data)) => {
                        this.sheet = active_sheet;
                        this.loaded = Some(sheet_data);
                        this.error = None;
                    }
                    Err(err) => {
                        this.loaded = None;
                        this.error = Some(err.reason());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_sheet(&mut self, index: u32, window: &mut Window, cx: &mut Context<Self>) {
        if index == self.sheet || self.error.is_some() {
            return;
        }
        self.sheet = index;
        self.reload(window, cx);
    }

    fn on_list_visible_window(
        &mut self,
        _visible_range: Range<usize>,
        bounds: Bounds<Pixels>,
        scroll_offset: Point<Pixels>,
        _item_height: Pixels,
        _item_count: usize,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let x_moved = (px_f64(self.scroll_offset.x) - px_f64(scroll_offset.x)).abs() > 0.5;
        self.viewport_bounds = bounds;
        self.scroll_offset = scroll_offset;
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
        let content_w = GUTTER_WIDTH + sheet.map_or(0.0, |s| s.cols as f64 * COL_WIDTH);
        let max_scroll = (content_w - vw).max(0.0);
        (-px_f64(self.scroll_offset.x)).max(0.0).min(max_scroll)
    }

    /// Visible column range in used-range indices, padded with a small margin.
    fn column_window(&self) -> Range<usize> {
        let Some(sheet) = self.loaded.as_ref() else {
            return 0..0;
        };
        let cols = sheet.cols as usize;
        let vw = px_f64(self.viewport_bounds.size.width);
        if vw <= 1.0 {
            return 0..cols.min(32);
        }
        let scroll_left = self.scroll_left();
        let first = (((scroll_left - GUTTER_WIDTH) / COL_WIDTH).floor().max(0.0) as usize)
            .saturating_sub(COL_WINDOW_MARGIN);
        let last = (((scroll_left - GUTTER_WIDTH + vw) / COL_WIDTH).ceil() as usize)
            .saturating_add(COL_WINDOW_MARGIN)
            .min(cols);
        first.min(last)..last
    }

    fn reveal_cell(&mut self, cell: CellRef) {
        let Some(sheet) = self.loaded.as_ref() else {
            return;
        };
        let rel_row = cell.0.saturating_sub(sheet.start.0) as usize;
        self.scroll.scroll_to_item(rel_row, ScrollStrategy::Top);

        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let j = cell.1.saturating_sub(sheet.start.1) as usize;
        let window = self.column_window();
        if j < window.start || j >= window.end {
            let target = if j < window.start {
                GUTTER_WIDTH + j as f64 * COL_WIDTH
            } else {
                (GUTTER_WIDTH + (j + 1) as f64 * COL_WIDTH - vw).max(0.0)
            };
            let content_w = GUTTER_WIDTH + sheet.cols as f64 * COL_WIDTH;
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
        if sheet.is_empty() || self.error.is_some() {
            return None;
        }
        let x = px_f64(position.x - self.viewport_bounds.origin.x);
        let y = px_f64(position.y - self.viewport_bounds.origin.y);
        if x < 0.0 || y < 0.0 {
            return None;
        }
        let scroll_top = (-px_f64(self.scroll_offset.y)).max(0.0);
        let row = ((y + scroll_top) / ROW_HEIGHT).floor();
        if row < 0.0 || row >= sheet.rows as f64 {
            return None;
        }
        // Content x minus the leading gutter offset; clicks on the sticky
        // gutter itself select nothing.
        let gx = x + self.scroll_left() - GUTTER_WIDTH;
        if gx < 0.0 {
            return None;
        }
        let col = (gx / COL_WIDTH).floor();
        if col >= sheet.cols as f64 {
            return None;
        }
        Some((sheet.start.0 + row as u32, sheet.start.1 + col as u32))
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.cell_at(event.position) else {
            return;
        };
        if event.modifiers.shift
            && let Some((anchor, _)) = self.selection
        {
            self.selection = Some((anchor, cell));
        } else {
            self.selection = Some((cell, cell));
        }
        self.drag_last = Some(cell);
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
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

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag_last = None;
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

    fn render_sheet_row(&self, rel_row: usize, cx: &mut Context<Self>) -> AnyElement {
        let sheet = self.loaded.as_ref().expect("rows render only when loaded");
        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let content_w = GUTTER_WIDTH + sheet.cols as f64 * COL_WIDTH;
        let row_w = vw.max(content_w);
        let scroll_left = self.scroll_left();
        let col_window = self.column_window();
        let border = cx.theme().border;

        let mut row = div()
            .relative()
            .w(px(row_w as f32))
            .h(px(ROW_HEIGHT as f32))
            .flex_shrink_0();

        for j in col_window.clone() {
            let cell = sheet
                .grid
                .get(rel_row)
                .and_then(|r| r.get(j))
                .cloned()
                .unwrap_or_else(SheetCell::blank);
            let mut cell_el = div()
                .absolute()
                .left(px((GUTTER_WIDTH + j as f64 * COL_WIDTH) as f32))
                .top_0()
                .w(px(COL_WIDTH as f32))
                .h(px(ROW_HEIGHT as f32))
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
            if !cell.text.is_empty() {
                cell_el = cell_el.child(cell.text);
            }
            row = row.child(cell_el);
        }

        // Selection segment: 1px accent border around the selected rectangle,
        // drawn per visible row between the cells and the sticky gutter.
        if let Some((r0, r1, c0, c1)) = self.selection_bounds()
            && rel_row >= r0
            && rel_row <= r1
            && c1 >= col_window.start
            && c0 <= col_window.end.saturating_sub(1)
        {
            let x = GUTTER_WIDTH + c0 as f64 * COL_WIDTH;
            let w = (c1 - c0 + 1) as f64 * COL_WIDTH;
            row = row.child(
                div()
                    .absolute()
                    .left(px(x as f32))
                    .top_0()
                    .w(px(w as f32))
                    .h(px(ROW_HEIGHT as f32))
                    .border_1()
                    .border_color(cx.theme().accent)
                    .when(rel_row == r0, |el| el.border_t_1())
                    .when(rel_row == r1, |el| el.border_b_1()),
            );
        }

        // Sticky row-number gutter pinned to the viewport's left edge.
        let number = sheet.start.0 + rel_row as u32 + 1;
        row = row.child(
            div()
                .absolute()
                .left(px(scroll_left as f32))
                .top_0()
                .w(px(GUTTER_WIDTH as f32))
                .h(px(ROW_HEIGHT as f32))
                .flex()
                .items_center()
                .justify_end()
                .px_1()
                .bg(cx.theme().muted)
                .border_r_1()
                .border_b_1()
                .border_color(border)
                .text_size(px(11.))
                .text_color(cx.theme().muted_foreground)
                .child(number.to_string()),
        );

        row.into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let scroll_left = self.scroll_left();
        let mut header = div()
            .relative()
            .h(px(HEADER_HEIGHT as f32))
            .w_full()
            .overflow_hidden()
            .bg(cx.theme().muted);
        for j in self.column_window() {
            let Some(sheet) = self.loaded.as_ref() else {
                break;
            };
            let label = column_label(sheet.start.1 + j as u32);
            header = header.child(
                div()
                    .absolute()
                    .left(px(
                        (GUTTER_WIDTH + j as f64 * COL_WIDTH - scroll_left) as f32
                    ))
                    .top_0()
                    .w(px(COL_WIDTH as f32))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .border_r_1()
                    .border_b_1()
                    .border_color(border)
                    .child(label),
            );
        }
        // Sticky corner over the scrolling labels.
        header = header.child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .w(px(GUTTER_WIDTH as f32))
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
            .h(px(STRIP_HEIGHT as f32))
            .w_full()
            .flex()
            .overflow_x_scroll()
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border);
        for (index, tab_name) in sheet.sheet_names.iter().enumerate() {
            let active = index == self.sheet as usize;
            let name_label = tab_name.clone();
            strip = strip.child(
                div()
                    .id(("sheet-tab", index))
                    .h_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .text_size(px(12. * self.zoom_scale() as f32))
                    .when(active, |el| {
                        el.bg(cx.theme().background)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .border_b_2()
                            .border_color(cx.theme().border)
                    })
                    .when(!active, |el| el.text_color(cx.theme().muted_foreground))
                    .child(name_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_sheet(index as u32, window, cx);
                    })),
            );
        }
        strip.into_any_element()
    }

    fn render_error_card(&self, reason: &str, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().muted;
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                div()
                    .max_w(px(420.))
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(name(&self.path)),
                    )
                    .child(div().text_size(px(12.)).text_color(muted).child(format!(
                        "Format: {}",
                        spreadsheet_format_from_extension(&self.path).unwrap_or("Sheet")
                    )))
                    .child(div().text_color(cx.theme().danger).child(reason.to_owned()))
                    .child(
                        div()
                            .mt_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("sheet-retry")
                                    .small()
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, w, cx| this.reload(w, cx))),
                            )
                            .child(
                                Button::new("sheet-reveal")
                                    .small()
                                    .label("Show in Finder")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Some(run) = &this.workspace_run {
                                            run(Command::ShowInFinder, w, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("sheet-open-with")
                                    .small()
                                    .label("Open With…")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Some(run) = &this.workspace_run {
                                            run(Command::OpenWith, w, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl crate::file_watch::Watched for SheetView {
    fn watch(&self) -> &crate::file_watch::FileWatch {
        &self.watch
    }
    fn watch_mut(&mut self) -> &mut crate::file_watch::FileWatch {
        &mut self.watch
    }
    fn changed_on_disk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.edits.is_dirty() {
            self.save_status =
                Some("File changed on disk — save or discard edits before reloading".into());
            cx.notify();
            return;
        }
        self.reload(w, cx);
    }
}

impl Focusable for SheetView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SheetView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let run_cb = self.workspace_run.clone();
        let is_editing = self.editing;
        let context_menu = move |mut menu: PopupMenu,
                                 w: &mut Window,
                                 _: &mut Context<PopupMenu>| {
            let run_copy = run_cb.clone();
            let run_edit = run_cb.clone();
            let run_save = run_cb.clone();
            menu = menu.item(
                PopupMenuItem::new(super::commands::shortcut_label(
                    "Copy Selection",
                    crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Sheet(
                        crate::viewer_commands::SheetCommand::CopySelection,
                    )),
                    w,
                ))
                .on_click(move |_, w, cx| {
                    if let Some(run) = &run_copy {
                        run(
                            crate::commands::Command::Viewer(
                                crate::viewer_commands::ViewerCommand::Sheet(
                                    crate::viewer_commands::SheetCommand::CopySelection,
                                ),
                            ),
                            w,
                            cx,
                        );
                    }
                }),
            );
            let edit_label = if is_editing {
                "View Spreadsheet"
            } else {
                "Edit Spreadsheet"
            };
            menu = menu
                .item(PopupMenuItem::new(edit_label).on_click(move |_, w, cx| {
                    if let Some(run) = &run_edit {
                        run(
                            crate::commands::Command::Viewer(
                                crate::viewer_commands::ViewerCommand::Sheet(
                                    crate::viewer_commands::SheetCommand::ToggleEdit,
                                ),
                            ),
                            w,
                            cx,
                        );
                    }
                }))
                .item(
                    PopupMenuItem::new("Save Spreadsheet").on_click(move |_, w, cx| {
                        if let Some(run) = &run_save {
                            run(
                                crate::commands::Command::Viewer(
                                    crate::viewer_commands::ViewerCommand::Sheet(
                                        crate::viewer_commands::SheetCommand::SaveEdits,
                                    ),
                                ),
                                w,
                                cx,
                            );
                        }
                    }),
                );
            // #326: standardized unified external-handoff commands; every
            // item rides the owning tab's dispatch path
            // (activation-before-dispatch) so a background pane's menu
            // acts on its own tab.
            let run_reveal = run_cb.clone();
            let run_open_with = run_cb.clone();
            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new("Show in Finder").on_click(move |_, w, cx| {
                        if let Some(run) = &run_reveal {
                            run(Command::ShowInFinder, w, cx);
                        }
                    }),
                );
            menu.item(PopupMenuItem::new("Open With…").on_click(move |_, w, cx| {
                if let Some(run) = &run_open_with {
                    run(Command::OpenWith, w, cx);
                }
            }))
        };

        let content: AnyElement = if let Some(reason) = self.error.clone() {
            self.render_error_card(&reason, cx)
        } else if !self.probed {
            div().size_full().into_any_element()
        } else {
            let row_count = self.loaded.as_ref().map_or(0, |s| s.rows as usize);
            let weak = cx.weak_entity();
            let empty = self.loaded.as_ref().is_some_and(|s| s.is_empty());
            let list = uniform_list(
                ("sheet-rows", self.watch.generation()),
                row_count,
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .filter(|i| this.loaded.as_ref().is_some_and(|s| *i < s.rows as usize))
                        .collect::<Vec<_>>()
                        .into_iter()
                        .map(|i| this.render_sheet_row(i, cx))
                        .collect()
                }),
            )
            .track_scroll(self.scroll.clone())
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
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(cx.theme().muted_foreground)
                        .child("Empty sheet"),
                );
            }
            body.into_any_element()
        };

        let edit_bar = self.editing.then(|| {
            let cell_ref = self
                .selection
                .map(|(_, head)| format!("{}{}", column_label(head.1), head.0 + 1))
                .unwrap_or_else(|| "A1".into());
            let status = self.save_status.clone().unwrap_or_else(|| {
                if self.edits.is_dirty() {
                    "Unsaved"
                } else {
                    "Edit mode"
                }
                .into()
            });
            div()
                .h(px(34.))
                .flex_shrink_0()
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .bg(cx.theme().muted)
                .border_b_1()
                .border_color(cx.theme().border)
                .child(div().text_size(px(12.)).child(cell_ref))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .child(gpui_component::input::Input::new(&self.edit_input).small()),
                )
                .child(
                    Button::new("sheet-apply-cell")
                        .label("Apply")
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| this.apply_inline_edit(cx))),
                )
                .child(
                    Button::new("sheet-undo-cell")
                        .label("Undo")
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.edits.undo().is_some() {
                                this.save_status = Some("Undid edit".into());
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("sheet-redo-cell")
                        .label("Redo")
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.edits.redo().is_some() {
                                this.save_status = Some("Redid edit".into());
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new("sheet-save-file")
                        .label("Save")
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.save_edits(cx).detach();
                        })),
                )
                .child(
                    Button::new("sheet-done-edit")
                        .label("View")
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.editing = false;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
                )
        });

        let surface = div()
            .id("sheet-viewer-surface")
            .key_context(crate::command_registry::KEY_CTX_SHEET)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            .bg(cx.theme().background)
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .children(edit_bar)
            .child(div().flex_1().min_h_0().relative().child(content));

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
        assert_eq!(trim_number(3.14159265), "3.141593");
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
        let stamp: FileStamp = None;
        let outcome = load_delimited_sheet(&path, stamp, 0, 7);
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
        assert_eq!(selection_tsv(&range, 0..2, 0..2), "Name\tQty\nWidget\t4");
        fs::remove_dir_all(dir).ok();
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
        let outcome = load_delimited_sheet(&path, None, 0, 0);
        match outcome.result {
            Err(LoadError::TooLarge { cells }) => assert!(cells > MAX_SHEET_CELLS),
            other => panic!("past the cap must reject"),
        }
        fs::remove_dir_all(dir).ok();
    }

    #[::core::prelude::v1::test]
    fn selection_copies_tsv_rows_and_cells() {
        let grid = grid_from(&[&["Name", "Qty"], &["Widget", "4"], &["Gadget", ""]]);
        assert_eq!(selection_tsv(&grid, 0..2, 0..2), "Name\tQty\nWidget\t4");
        assert_eq!(selection_tsv(&grid, 1..3, 0..2), "Widget\t4\nGadget\t");
        assert_eq!(selection_tsv(&grid, 0..1, 1..2), "Qty");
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
        assert!(outcome.stamp.is_some());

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
        assert_eq!(outcome.stamp, None);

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
        }
    }

    #[::core::prelude::v1::test]
    fn save_actions_follow_loaded_types_not_parse_attempts() {
        // Loaded strings stay strings verbatim — no parse coercion.
        assert_eq!(
            save_action(CellKind::Text, "00123", "00123"),
            SaveAction::Text
        );
        // A numeric cell re-parses the edited text.
        assert_eq!(
            save_action(CellKind::Number(123.0), "123", "00123"),
            SaveAction::Number(123.0)
        );
        assert_eq!(
            save_action(CellKind::Number(4.0), "4", "abc"),
            SaveAction::Text
        );
        assert_eq!(
            save_action(CellKind::Number(4.0), "4", "inf"),
            SaveAction::Text
        );
        // Blank cells: typed numbers become numbers, text stays text.
        assert_eq!(save_action(CellKind::Blank, "", "hello"), SaveAction::Text);
        assert_eq!(
            save_action(CellKind::Blank, "", "42"),
            SaveAction::Number(42.0)
        );
        // Bools: TRUE/FALSE spellings persist as bools, anything else text.
        assert_eq!(
            save_action(CellKind::Bool(false), "FALSE", "TRUE"),
            SaveAction::Bool(true)
        );
        assert_eq!(
            save_action(CellKind::Bool(false), "FALSE", "maybe"),
            SaveAction::Text
        );
        // Untouched datetimes keep their exact serial and display format;
        // edited ones fall back to the numeric/text rules.
        assert_eq!(
            save_action(
                CellKind::Serial(45000.0, DATE_NUM_FORMAT),
                "2023-03-15",
                "2023-03-15"
            ),
            SaveAction::Serial(45000.0, DATE_NUM_FORMAT)
        );
        assert_eq!(
            save_action(
                CellKind::Serial(45000.0, DATE_NUM_FORMAT),
                "2023-03-15",
                "2023"
            ),
            SaveAction::Number(2023.0)
        );
        // Empty stays empty.
        assert_eq!(save_action(CellKind::Text, "x", ""), SaveAction::Skip);
        assert_eq!(save_action(CellKind::Blank, "", ""), SaveAction::Skip);
    }

    #[::core::prelude::v1::test]
    fn save_refusal_prioritizes_reasons() {
        // An allowed plain single-sheet xlsx has no refusal.
        assert_eq!(
            save_refusal(1, Path::new("a.xlsx"), WorkbookContainer::Xlsx, false),
            None
        );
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

        // A formula-free single sheet scans clean and stays saveable.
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
        .expect("formula-free single sheet saves");
        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn round_trip_preserves_loaded_cell_types_verbatim() {
        let dir = std::env::temp_dir().join(format!("omni-xlsx-types-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("types.xlsx");
        write_fixture(&path, |book| {
            let sheet = book.add_worksheet().set_name("Data").unwrap();
            sheet.write_string(0, 0, "00123").unwrap();
            sheet.write(0, 1, 4).unwrap();
            // (0,2) stays empty inside the used range.
            sheet.write_string(0, 3, "z").unwrap();
            sheet.write_boolean(1, 0, true).unwrap();
            let date_fmt = rust_xlsxwriter::Format::new().set_num_format("yyyy-mm-dd");
            sheet
                .write_number_with_format(2, 0, 45000.0, &date_fmt)
                .unwrap();
        });

        let (_, loaded) = load_workbook_sheet(&path, 0).result.expect("load");
        assert_eq!(loaded.container, WorkbookContainer::Xlsx);
        assert!(!loaded.has_formulas);
        perform_save(&path, &loaded, &omni_core::sheet_edit::SheetEdits::new(), 0)
            .expect("single-sheet plain xlsx saves");

        let mut wb = calamine::open_workbook_auto(&path).expect("reopen");
        let range = wb.worksheet_range("Data").expect("Data sheet");
        assert_eq!(
            range.get_value((0, 0)),
            Some(&Data::String("00123".to_owned()))
        );
        assert!(matches!(range.get_value((0, 1)), Some(Data::Float(f)) if *f == 4.0));
        // Empty stays empty.
        assert!(matches!(range.get_value((0, 2)), None | Some(Data::Empty)));
        assert_eq!(range.get_value((0, 3)), Some(&Data::String("z".to_owned())));
        assert_eq!(range.get_value((1, 0)), Some(&Data::Bool(true)));
        match range.get_value((2, 0)) {
            Some(Data::DateTime(dt)) => assert!((dt.as_f64() - 45000.0).abs() < 1e-9),
            other => panic!("date cell must survive as a date-formatted serial, got {other:?}"),
        }

        // Edited cells keep their loaded type: a string cell edited stays a
        // string, a numeric cell edited to non-numeric text becomes text,
        // and numeric edits stay numeric.
        let (_, reloaded) = load_workbook_sheet(&path, 0).result.expect("reload");
        let mut edits = omni_core::sheet_edit::SheetEdits::new();
        assert!(edits.set_cell(0, 0, 0, "00123", "00124".to_owned()));
        assert!(edits.set_cell(0, 0, 1, "4", "not-a-number".to_owned()));
        perform_save(&path, &reloaded, &edits, 0).expect("edited save");

        let mut wb = calamine::open_workbook_auto(&path).expect("reopen edited");
        let range = wb.worksheet_range("Data").expect("Data sheet");
        assert_eq!(
            range.get_value((0, 0)),
            Some(&Data::String("00124".to_owned()))
        );
        assert_eq!(
            range.get_value((0, 1)),
            Some(&Data::String("not-a-number".to_owned()))
        );

        // A cell that reached disk as text keeps text type: the loaded
        // variant rules, so a numeric-looking edit into it never flips the
        // column back silently.
        let (_, reloaded) = load_workbook_sheet(&path, 0).result.expect("reload 2");
        let mut edits = omni_core::sheet_edit::SheetEdits::new();
        assert!(edits.set_cell(0, 0, 1, "not-a-number", "7.25".to_owned()));
        perform_save(&path, &reloaded, &edits, 0).expect("text-cell numeric edit save");
        let mut wb = calamine::open_workbook_auto(&path).expect("reopen text-cell");
        let range = wb.worksheet_range("Data").expect("Data sheet");
        assert_eq!(
            range.get_value((0, 1)),
            Some(&Data::String("7.25".to_owned()))
        );

        // A numeric cell edited to another number writes back as a number.
        // The fixture's only cell sits at absolute (0,1) = relative (0,0).
        let types2 = dir.join("types2.xlsx");
        write_fixture(&types2, |book| {
            let sheet = book.add_worksheet().set_name("Data").unwrap();
            sheet.write(0, 1, 4).unwrap();
        });
        let (_, reloaded) = load_workbook_sheet(&types2, 0).result.expect("reload 3");
        assert_eq!(reloaded.start, (0, 1));
        let mut edits = omni_core::sheet_edit::SheetEdits::new();
        assert!(edits.set_cell(0, 0, 0, "4", "9.5".to_owned()));
        perform_save(&types2, &reloaded, &edits, 0).expect("numeric edit save");
        let mut wb = calamine::open_workbook_auto(&types2).expect("reopen numeric");
        let range = wb.worksheet_range("Data").expect("Data sheet");
        match range.get_value((0, 1)) {
            Some(Data::Float(f)) if *f == 9.5 => {}
            other => panic!("numeric edit must write a number, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn unique_temp_sibling_beats_a_preempted_name() {
        let dir = std::env::temp_dir().join(format!("omni-xlsx-tempt-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("raced.xlsx");
        write_fixture(&path, |book| {
            let sheet = book.add_worksheet().set_name("Data").unwrap();
            sheet.write(0, 0, "v1").unwrap();
        });
        // Pre-create exactly the temp name the next save would mint: the
        // save must advance past it, never truncate it, and still succeed.
        let preempted = save_temp_sibling(&path);
        fs::write(&preempted, b"sentinel-content").unwrap();

        let (_, loaded) = load_workbook_sheet(&path, 0).result.expect("load");
        perform_save(&path, &loaded, &omni_core::sheet_edit::SheetEdits::new(), 0)
            .expect("save succeeds past a preempted temp name");

        // rust_xlsxwriter output is deterministic, so an unchanged rewrite is
        // byte-identical — verify the atomic rewrite by re-parsing instead.
        let mut saved = calamine::open_workbook_auto(&path).expect("reparse saved target");
        let range = saved.worksheet_range("Data").expect("Data sheet");
        assert_eq!(range.get((0, 0)).map(|v| v.to_string()), Some("v1".into()));
        assert_eq!(
            fs::read(&preempted).unwrap(),
            b"sentinel-content",
            "the preempted file must stay untouched"
        );
        // No fixed-name temp litter survives the atomic rename.
        assert!(!dir.read_dir().unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".omni-tmp")
        }));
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
}
