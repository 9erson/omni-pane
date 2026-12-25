//! Detected tables as CSV, and which cells a workbook may hold as numbers.

pub const NO_TABLES: &str = "No tables detected on these pages · nothing was written";

/// The number a cell holds only when writing it loses nothing: no leading
/// zeros, padding, separators or digits beyond a double's precision.
pub fn as_number(cell: &str) -> Option<f64> {
    let value: f64 = cell.parse().ok()?;
    let digits = cell.chars().filter(char::is_ascii_digit).count();
    (value.is_finite() && digits <= 15 && value.to_string() == cell).then_some(value)
}

/// One CSV per call; several tables are separated by a blank line. A cell a
/// spreadsheet would run as a formula gets a leading apostrophe.
pub fn to_csv(tables: &[&Vec<Vec<String>>]) -> String {
    tables
        .iter()
        .map(|rows| {
            let safe: Vec<Vec<String>> = rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|cell| {
                            if cell.starts_with(['=', '+', '-', '@', '\t', '\r'])
                                && as_number(cell).is_none()
                            {
                                format!("'{cell}")
                            } else {
                                cell.clone()
                            }
                        })
                        .collect()
                })
                .collect();
            crate::csv::serialize_delimited(&safe, ',')
        })
        .collect::<Vec<_>>()
        .join("\n")
}
