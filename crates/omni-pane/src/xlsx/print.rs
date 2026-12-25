//! PDF from the Spreadsheet Export panel (#602): the panel's scope as one
//! print document for the WebKit seam. Reads only; edits stay unsaved.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::Context;
use omni_core::table_pdf::{self, Table};
use omni_core::web_pdf::PageSetup;

use super::{ExportData, Format, Scope, SheetView, load_workbook_sheet};

impl ExportData<'_> {
    /// Hidden rows and columns are left out.
    fn table(&self) -> Table {
        let start = self.sheet.start;
        let concealed = self.sheet.inventory.concealed.as_ref();
        let shown_row =
            |r: usize| concealed.is_none_or(|h| !h.rows.contains(&(start.0 + r as u32)));
        let cols: Vec<usize> = self
            .cols
            .clone()
            .filter(|&c| concealed.is_none_or(|h| !h.cols.contains(&(start.1 + c as u32))))
            .collect();
        let row = |r: usize| {
            cols.iter()
                .map(|&c| self.value(r, c).to_owned())
                .collect::<Vec<_>>()
        };
        Table {
            name: self
                .sheet
                .sheet_names
                .get(self.index as usize)
                .cloned()
                .unwrap_or_default(),
            // Row 0 heads every page, whether or not the scope includes it.
            header: (self.header && shown_row(0)).then(|| row(0)),
            rows: self
                .rows
                .iter()
                .filter(|&&r| (!self.header || r != 0) && shown_row(r))
                .map(|&r| row(r))
                .collect(),
        }
    }
}

#[cfg(test)]
impl SheetView {
    /// Header on; `None` keeps the sheet scope, else the whole workbook or
    /// one selected row.
    pub(crate) fn set_pdf_scope_for_test(&mut self, workbook: Option<bool>) {
        self.header = true;
        if workbook == Some(true) {
            self.export.scope = Scope::Workbook;
        } else if workbook == Some(false) {
            self.export.scope = Scope::Selection;
            self.selection = Some(((2, 0), (2, 1)));
        }
    }
}

impl SheetView {
    /// `Convert…` to PDF: the panel's choices, written to `wanted`.
    pub(crate) fn export_pdf(&mut self, wanted: Option<PathBuf>, cx: &mut Context<Self>) {
        self.export.format = Format::Pdf;
        self.write_pdf(wanted, cx);
    }

    pub(super) fn write_pdf(&mut self, wanted: Option<PathBuf>, cx: &mut Context<Self>) {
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
        let stamp = self.loaded_stamp;
        let generation = self.shell.watch.generation();
        let workbook = options.scope == Scope::Workbook;
        let wanted = wanted.unwrap_or_else(|| {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            path.with_file_name(if workbook {
                format!("{stem}.pdf")
            } else {
                format!("{stem}-sheet-{}.pdf", active + 1)
            })
        });
        let title = crate::name(&path);
        let (document_title, source) = (title.clone(), path.clone());
        // What the finished export has to say about hidden content.
        let notes = Arc::new(Mutex::new(BTreeSet::new()));
        let noted = notes.clone();
        let input = crate::web_pdf::Input::Document(Box::new(move || {
            let indices = if workbook {
                0..loaded.sheet_names.len() as u32
            } else {
                active..active + 1
            };
            let mut tables = Vec::new();
            let note = |text: &'static str| {
                noted.lock().unwrap_or_else(|e| e.into_inner()).insert(text);
            };
            for index in indices {
                let sheet = if index == active {
                    loaded.clone()
                } else {
                    crate::file_watch::check_save_conflict(&source, stamp)
                        .map_err(|e| e.to_string())?;
                    let (actual, other) = load_workbook_sheet(&source, index)
                        .result
                        .map_err(|e| e.reason().to_string())?;
                    if actual != index || other.sheet_names != loaded.sheet_names {
                        return Err("Workbook changed".into());
                    }
                    other
                };
                let hidden_tab = sheet
                    .sheet_names
                    .get(index as usize)
                    .is_some_and(|name| sheet.inventory.hidden.contains(name));
                if hidden_tab {
                    note("Hidden sheets, rows and columns were left out");
                    continue;
                }
                match &sheet.inventory.concealed {
                    Some(h) if !h.rows.is_empty() || !h.cols.is_empty() => {
                        note("Hidden sheets, rows and columns were left out");
                    }
                    None if sheet.delimited.is_none() => {
                        note("Hidden rows and columns cannot be detected in this format");
                    }
                    _ => {}
                }
                let all;
                let (indices, cols) = match options.scope {
                    Scope::Visible | Scope::Selection => (&order[rows.clone()], cols.clone()),
                    _ => {
                        all = (0..sheet.rows as usize).collect::<Vec<_>>();
                        (&all[..], 0..sheet.cols as usize)
                    }
                };
                // An empty sheet has no page; a header alone still counts.
                if indices.is_empty() || cols.is_empty() {
                    continue;
                }
                let table = ExportData {
                    sheet: &sheet,
                    edits: &edits,
                    index,
                    rows: indices,
                    cols,
                    header,
                }
                .table();
                // Every column, or every row, of this scope may be hidden.
                let width = table.header.iter().chain(&table.rows).map(Vec::len).max();
                if width.is_some_and(|w| w > 0) {
                    tables.push(table);
                }
            }
            if tables.is_empty() {
                return Err("Empty sheet or range".into());
            }
            let (html, setup) = table_pdf::document(
                &document_title,
                &tables,
                options.orientation,
                !options.split_columns,
            )?;
            Ok(crate::web_pdf::Document {
                html: html.into_bytes(),
                utf8: true,
                root: None,
                setup: Some(setup),
            })
        }));
        let (job, served) = crate::web_pdf::job(
            format!("Export {title} as PDF"),
            path,
            wanted,
            PageSetup::default(),
            input,
            None,
            cx.background_executor().clone(),
        );
        cx.spawn(async move |_, _| served.await).detach();
        let (job_id, finished) = crate::jobs::JobManager::global(cx)
            .update(cx, |jobs, cx| jobs.submit_observed(job, cx));
        self.shell.load.exporting = Some(job_id);
        self.save_status = Some("Exporting PDF…".into());
        cx.spawn(async move |weak, cx| {
            let Ok(outcome) = finished.await else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.shell.load.exporting = None;
                if this.shell.watch.fresh(generation) {
                    this.save_status = match outcome.state {
                        omni_core::jobs::JobState::Succeeded => {
                            let notes = notes.lock().unwrap_or_else(|e| e.into_inner());
                            outcome.message.map(|message| {
                                [message.as_str()]
                                    .into_iter()
                                    .chain(notes.iter().copied())
                                    .collect::<Vec<_>>()
                                    .join(" · ")
                            })
                        }
                        omni_core::jobs::JobState::Cancelled => Some("Export cancelled".into()),
                        _ => outcome.first_error,
                    };
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
