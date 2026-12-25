//! Explorer "Merge CSVs / Sheets into Workbook…" (#645): each file (or each
//! sheet of a workbook) becomes a named sheet of one `.xlsx`, or every row is
//! concatenated into one CSV. Sources are only read.

use std::path::{Path, PathBuf};

use gpui::{Context, PromptLevel, Window};
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};
use omni_core::ods_write::{Cell, Sheet, sheet_names};
use omni_core::sheet_convert;

use crate::Workspace;
use crate::jobs::JobManager;

const MAX_CELLS: usize = 2_000_000;

fn delimited(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("csv") || e.eq_ignore_ascii_case("tsv"))
}

fn read_sheets(path: &Path) -> Result<Vec<Sheet>, String> {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if !delimited(path) {
        let sheets = crate::xlsx::workbook_cells(path)?;
        let single = sheets.len() == 1;
        return Ok(sheets
            .into_iter()
            .map(|sheet| Sheet {
                name: if single {
                    stem.clone()
                } else {
                    format!("{stem} {}", sheet.name)
                },
                rows: sheet.rows,
            })
            .collect());
    }
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > sheet_convert::MAX_BYTES {
        return Err("File exceeds 64 MiB".into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let tab = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("tsv"))
        .then_some('\t');
    let rows = sheet_convert::decode(&bytes)
        .and_then(|text| sheet_convert::read_table(&text, tab))
        .map_err(|e| format!("{e:#}"))?;
    Ok(vec![Sheet {
        name: stem,
        rows: rows
            .into_iter()
            .map(|row| row.into_iter().map(Cell::Text).collect())
            .collect(),
    }])
}

fn workbook(sheets: &[Sheet]) -> Result<Vec<u8>, rust_xlsxwriter::XlsxError> {
    let mut book = rust_xlsxwriter::Workbook::new();
    let names = sheet_names(sheets.iter().map(|s| s.name.as_str()));
    for (sheet, name) in sheets.iter().zip(names) {
        let out = book.add_worksheet();
        out.set_name(name)?;
        for (r, row) in sheet.rows.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let (r, c) = (r as u32, u16::try_from(c).unwrap_or(u16::MAX));
                match cell {
                    // Literal text, even if it starts with '='.
                    Cell::Text(text) if !text.is_empty() => {
                        out.write_string(r, c, text)?;
                    }
                    Cell::Text(_) => {}
                    Cell::Number(n) => {
                        out.write_number(r, c, *n)?;
                    }
                    Cell::Bool(b) => {
                        out.write_boolean(r, c, *b)?;
                    }
                }
            }
        }
    }
    book.save_to_buffer()
}

/// Concatenated rows, in selection order, header rows included.
fn combined_csv(sheets: &[Sheet]) -> String {
    let rows: Vec<Vec<String>> = sheets
        .iter()
        .flat_map(|sheet| &sheet.rows)
        .map(|row| {
            row.iter()
                .map(|cell| match cell {
                    Cell::Text(text) => text.clone(),
                    Cell::Number(n) => n.to_string(),
                    Cell::Bool(b) => b.to_string(),
                })
                .collect()
        })
        .collect();
    sheet_convert::write_table(&rows, ',', false, "\n")
}

/// One managed job writing `wanted`, a name the user picked. A `.csv` name
/// concatenates; anything else is a workbook.
pub(crate) fn job(paths: Vec<PathBuf>, wanted: PathBuf) -> Job {
    let first = paths.first().cloned().into_iter().collect();
    Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        "Merge into Workbook",
        first,
        move |ctx, _| {
            let mut sheets = Vec::new();
            let mut cells = 0;
            for (index, path) in paths.iter().enumerate() {
                ctx.check()?;
                ctx.fraction(index as f32 / (paths.len() + 1) as f32);
                let read = read_sheets(path).map_err(|e| format!("{}: {e}", crate::name(path)))?;
                cells += read
                    .iter()
                    .flat_map(|s| &s.rows)
                    .map(Vec::len)
                    .sum::<usize>();
                if cells > MAX_CELLS {
                    return Err("The merged table would exceed 2,000,000 cells".into());
                }
                sheets.extend(read);
            }
            let bytes = if wanted
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("csv"))
            {
                combined_csv(&sheets).into_bytes()
            } else {
                workbook(&sheets).map_err(|e| e.to_string())?
            };
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file("merged");
            std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
            ctx.publish(&staged, &wanted, Collision::Refuse)?;
            ctx.completion_message(format!(
                "Merged {} files into {}",
                paths.len(),
                crate::name(&wanted)
            ));
            Ok(())
        },
    )
}

impl Workspace {
    pub(crate) fn merge_sheets(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !sheet_convert::merge_applicable(&paths) {
            self.report_toast("Select two or more CSV files or spreadsheets to merge", cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Info,
            "Merge into which format?",
            Some("A workbook keeps one sheet per file. A combined CSV appends all rows, repeated header rows included. Formulas become their last results; styles are dropped."),
            &["Excel Workbook…", "Combined CSV…", "Cancel"],
            cx,
        );
        let folder = paths[0].parent().unwrap_or(Path::new(".")).to_path_buf();
        cx.spawn(async move |_, cx| {
            let name = match answer.await {
                Ok(0) => "Merged.xlsx",
                Ok(1) => "Merged.csv",
                _ => return,
            };
            let Ok(choice) = cx.update(|cx| cx.prompt_for_new_path(&folder, Some(name))) else {
                return;
            };
            if let Ok(Ok(Some(wanted))) = choice.await {
                let _ = cx.update(|cx| {
                    JobManager::global(cx).update(cx, |jobs, cx| {
                        jobs.submit(job(paths, wanted), cx);
                    });
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use calamine::{Data, Reader as _};

    #[gpui::test]
    fn merging_builds_named_sheets_through_the_job_manager(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("omni-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.csv"), dir.join("b.tsv"));
        std::fs::write(&a, "id\n007\n").unwrap();
        std::fs::write(&b, "id\t=x\n").unwrap();
        let out = dir.join("Merged.xlsx");
        let csv = dir.join("Merged.csv");
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(crate::Preferences(Default::default()));
            cx.set_global(crate::Database(
                omni_core::store::Store::open(Path::new(":memory:")).unwrap(),
            ));
            crate::commands::install(cx);
            JobManager::global(cx).update(cx, |jobs, cx| {
                jobs.submit(job(vec![a.clone(), b.clone()], out.clone()), cx);
                jobs.submit(job(vec![a.clone(), b.clone()], csv.clone()), cx);
            });
        });
        cx.run_until_parked();
        let mut book: calamine::Xlsx<_> = calamine::open_workbook(&out).unwrap();
        assert_eq!(book.sheet_names(), ["a", "b"]);
        let range = book.worksheet_range("a").unwrap();
        assert_eq!(range.get_value((1, 0)), Some(&Data::String("007".into())));
        assert_eq!(std::fs::read_to_string(&csv).unwrap(), "id\n007\nid,=x\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
