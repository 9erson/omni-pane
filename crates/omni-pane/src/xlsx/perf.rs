//! `xlsx_open_1m_rows` baseline: the calamine load the spreadsheet tab runs
//! (`super::load_workbook_sheet`), against a synthetic 1M-row workbook.
//!
//! The workbook is built with `rust_xlsxwriter` (already linked) once per
//! run, outside the timed sections. 1,000,000 rows x 2 columns sits exactly
//! at the app's 2,000,000-cell sheet cap. Run with
//! `cargo test -p omni-pane perf_baseline -- --nocapture`.

use std::fs;
use std::time::Instant;

fn bench(name: &'static str, warmup: usize, samples: usize, mut f: impl FnMut()) {
    for _ in 0..warmup {
        f();
    }
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        f();
        times.push(start.elapsed().as_secs_f64() * 1_000.0);
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let min = times[0];
    let median = if samples % 2 == 0 {
        (times[samples / 2 - 1] + times[samples / 2]) / 2.0
    } else {
        times[samples / 2]
    };
    let p95_index = ((0.95 * samples as f64).ceil() as usize).saturating_sub(1);
    let p95 = times[p95_index.min(samples - 1)];
    println!("perf {name} median_ms={median:.2} p95_ms={p95:.2} min_ms={min:.2} samples={samples}");
}

#[test]
fn perf_baseline_xlsx_open_1m_rows() {
    let dir = std::env::temp_dir().join(format!("omni-perf-xlsx-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create fixture dir");
    let path = dir.join("perf-1m-rows.xlsx");

    let mut workbook = rust_xlsxwriter::Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write(0, 0, "id").expect("header col a");
    sheet.write(0, 1, "value").expect("header col b");
    // 999,999 data rows + 1 header row = 1,000,000 rows; 2 columns keeps the
    // cell total at the app's 2,000,000-cell cap.
    for row in 1..1_000_000u32 {
        sheet.write(row, 0, row).expect("id cell");
        sheet
            .write(row, 1, (row % 1000) as f64 / 4.0)
            .expect("value cell");
    }
    workbook.save(&path).expect("save xlsx fixture");

    let preview = super::load_workbook_preview(&path, 0).expect("preview loads");
    let (_, sheet) = preview.result.expect("preview ok");
    assert!(sheet.preview, "marked preview");
    assert_eq!(sheet.rows, super::PREVIEW_ROWS, "head rows capped");
    bench("xlsx_open_1m_rows_preview", 1, 5, || {
        let out = super::load_workbook_preview(&path, 0).expect("preview");
        assert!(out.result.is_ok(), "preview ok");
    });

    let outcome = super::load_workbook_sheet(&path, 0);
    assert!(
        outcome.result.is_ok(),
        "fixture workbook must load: {:?}",
        outcome.result.err()
    );
    bench("xlsx_open_1m_rows", 1, 5, || {
        let outcome = super::load_workbook_sheet(&path, 0);
        assert!(outcome.result.is_ok(), "load workbook");
    });

    let _ = fs::remove_dir_all(&dir);
}
