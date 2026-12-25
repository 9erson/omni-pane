//! PDF to Word, and its tables to XLSX or CSV (#608).

use std::sync::Arc;

use omni_core::convert::OptionValue;
use omni_core::jobs::JobContext;
use omni_core::pdf_layout::{self, Block, NO_TABLES, Picture};

use super::super::thumbs::on_engine;
use super::*;

fn flag(values: &OptionValues, key: &str, default: bool) -> bool {
    values
        .get(key)
        .and_then(OptionValue::as_bool)
        .unwrap_or(default)
}

/// The `index`th image object of a page, as `geometry` counted them.
fn picture(bytes: &Arc<Vec<u8>>, page: u32, index: usize, size: (f32, f32)) -> Option<Picture> {
    // Specks and rules drawn as images are not pictures.
    if size.0 < 8.0 || size.1 < 8.0 {
        return None;
    }
    let bytes = bytes.clone();
    on_engine(move |pdfium| {
        let doc = super::open(pdfium, &bytes)?;
        let failed = || "Cannot read an image".to_owned();
        let page = doc.pages().get(page as u16).map_err(|_| failed())?;
        // The same filter as `geometry`, so indices agree.
        let visible = geometry::bounds_of(&page);
        let object = page
            .objects()
            .iter()
            .filter(|o| {
                o.as_image_object().is_some()
                    && o.bounds()
                        .is_ok_and(|b| geometry::on_page(visible, b.to_rect()))
            })
            .nth(index)
            .ok_or_else(failed)?;
        let image = object
            .as_image_object()
            .ok_or_else(failed)?
            .get_processed_image(&doc)
            .map_err(|_| failed())?;
        let mut png = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|_| failed())?;
        Ok(Picture {
            png: png.into_inner(),
            width: size.0,
            height: size.1,
        })
    })
    .ok()
}

pub(super) fn docx(ctx: &JobContext, source: &Path, values: &OptionValues) -> Result<(), String> {
    let (document, geometry) = structure(ctx, source, values)?;
    let range = values
        .get("page_range")
        .and_then(OptionValue::as_text)
        .unwrap_or_default();
    let (bytes, total) = shown_bytes(source)?;
    let pages = pdf_raster::selected_pages(range, total)?;
    let images = flag(values, "images", true);
    let mut placed = 0;
    let package = pdf_layout::to_docx(&document, &mut |page, index| {
        if !images || ctx.is_cancelled() {
            return None;
        }
        let rect = geometry.get(page)?.images.get(index)?;
        let size = (rect.x1 - rect.x0, rect.y1 - rect.y0);
        let found = picture(&bytes, *pages.get(page)?, index, size);
        placed += usize::from(found.is_some());
        found
    })?;
    publish(ctx, source, ".docx", &package)?;
    let headings = document
        .blocks
        .iter()
        .filter(|b| matches!(b, Block::Heading { .. }))
        .count();
    ctx.completion_message(format!(
        "Word copy with {headings} headings, {} tables, {placed} images · Reflowed: page layout is not reproduced",
        document.tables().count()
    ));
    Ok(())
}

pub(super) fn tables(
    ctx: &JobContext,
    source: &Path,
    values: &OptionValues,
    workbook: bool,
) -> Result<(), String> {
    let (document, _) = structure(ctx, source, values)?;
    let tables: Vec<_> = document.tables().collect();
    if tables.is_empty() {
        return Err(NO_TABLES.into());
    }
    let combine = flag(values, "combine", false);
    if workbook {
        let bytes = xlsx(&tables, combine).map_err(|e| format!("Cannot write XLSX: {e}"))?;
        publish(ctx, source, "-tables.xlsx", &bytes)?;
    } else if combine || tables.len() == 1 {
        let text = pdf_layout::to_csv(&tables);
        publish(ctx, source, "-tables.csv", text.as_bytes())?;
    } else {
        for (i, table) in tables.iter().enumerate() {
            let text = pdf_layout::to_csv(&[table]);
            publish(
                ctx,
                source,
                &format!("-table-{}.csv", i + 1),
                text.as_bytes(),
            )?;
        }
    }
    ctx.completion_message(format!("Exported {} tables", tables.len()));
    Ok(())
}

fn xlsx(
    tables: &[&Vec<Vec<String>>],
    combine: bool,
) -> Result<Vec<u8>, rust_xlsxwriter::XlsxError> {
    let mut book = rust_xlsxwriter::Workbook::new();
    let sheets: Vec<Vec<&Vec<Vec<String>>>> = if combine {
        vec![tables.to_vec()]
    } else {
        tables.iter().map(|&t| vec![t]).collect()
    };
    for (n, group) in sheets.iter().enumerate() {
        let sheet = book.add_worksheet();
        sheet.set_name(if combine {
            "Tables".to_owned()
        } else {
            format!("Table {}", n + 1)
        })?;
        let mut at = 0u32;
        for table in group {
            for row in table.iter() {
                for (col, cell) in row.iter().enumerate() {
                    let col = col as u16;
                    match pdf_layout::as_number(cell) {
                        Some(number) => sheet.write_number(at, col, number)?,
                        // Literal text, even when it looks like a formula.
                        None => sheet.write_string(at, col, cell)?,
                    };
                }
                at += 1;
            }
            // A blank row between combined tables.
            at += 1;
        }
    }
    book.save_to_buffer()
}

impl Workspace {
    /// Count the tables while the sheet is open, so the user sees what would
    /// be written before asking for it.
    pub(super) fn preview_table_count(
        &mut self,
        source: PathBuf,
        range: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = Arc::new(std::sync::Mutex::new(None));
        let slot = found.clone();
        let values: OptionValues = [("page_range".to_owned(), OptionValue::Text(range))]
            .into_iter()
            .collect();
        let job = Job::new(
            JobKind::PdfExport,
            ConcurrencyClass::CpuBounded,
            "Detect Tables",
            vec![source.clone()],
            move |ctx, source| {
                let count = structure(ctx, source, &values).map(|(d, _)| d.tables().count());
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(count);
                ctx.skip("Preview only");
                Ok(())
            },
        );
        let (_, finished) = crate::jobs::JobManager::global(cx)
            .update(cx, |jobs, cx| jobs.submit_observed(job, cx));
        cx.spawn_in(window, async move |weak, cx| {
            let _ = finished.await;
            let count = found.lock().unwrap_or_else(|e| e.into_inner()).take();
            let note = match count {
                Some(Ok(0)) => NO_TABLES.to_owned(),
                Some(Ok(1)) => "1 table detected".into(),
                Some(Ok(n)) => format!("{n} tables detected"),
                Some(Err(reason)) => reason,
                None => return,
            };
            let _ = weak.update(cx, |ws, cx| ws.annotate_convert_sheet(&source, &note, cx));
        })
        .detach();
    }
}
