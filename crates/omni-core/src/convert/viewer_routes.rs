//! PDF, spreadsheet and Word exports the desktop viewers already implement
//! (#625). Declared here so `Convert…` has one catalog; `omni-pane` runs them
//! from the saved file.

use super::*;

/// Every route's source formats, one row per source group.
const EXPORTS: &[(&str, &[FormatId], FormatId, &str)] = &[
    ("pdf.png", PDF, FormatId::Png, "One PNG per page at 2×"),
    ("pdf.jpeg", PDF, FormatId::Jpeg, "One JPEG per page at 2×"),
    (
        "pdf.txt",
        PDF,
        FormatId::PlainText,
        "Extract the text layer",
    ),
    // Markdown first: it stays the default for a CSV tab.
    ("sheet.md", TABLES, FormatId::Markdown, "Markdown table"),
    (
        "sheet.json",
        TABLES,
        FormatId::Json,
        "JSON array of records",
    ),
    (
        "sheet.jsonl",
        TABLES,
        FormatId::JsonLines,
        "One JSON record per line",
    ),
    ("sheet.html", TABLES, FormatId::Html, "Plain HTML table"),
    (
        "sheet.xlsx",
        &[FormatId::Csv, FormatId::Tsv, FormatId::Ods],
        FormatId::Xlsx,
        "Excel workbook",
    ),
    ("sheet.csv", BOOKS, FormatId::Csv, "Comma-separated values"),
    ("sheet.tsv", BOOKS, FormatId::Tsv, "Tab-separated values"),
    (
        "sheet.xlsx.ods",
        &[FormatId::Xlsx],
        FormatId::Ods,
        "OpenDocument Spreadsheet",
    ),
    ("sheet.pdf", TABLES, FormatId::Pdf, "Paginated table"),
    ("word.md", WORD, FormatId::Markdown, "Approximate Markdown"),
    ("word.html", WORD, FormatId::Html, "Approximate HTML"),
    ("word.txt", WORD, FormatId::PlainText, "Text only"),
    ("word.csv", WORD, FormatId::Csv, "Every table as CSV"),
    ("word.media", WORD, FormatId::Zip, "Embedded media as a ZIP"),
    (
        "word.pdf",
        &[FormatId::Docx, FormatId::Odt, FormatId::Rtf],
        FormatId::Pdf,
        "Paginated PDF with selectable text",
    ),
];

const PDF: &[FormatId] = &[FormatId::Pdf];
const WORD: &[FormatId] = &[FormatId::Docx];
const BOOKS: &[FormatId] = &[FormatId::Xlsx, FormatId::Ods];
const TABLES: &[FormatId] = &[FormatId::Csv, FormatId::Tsv, FormatId::Xlsx, FormatId::Ods];

pub(super) fn add(routes: &mut Vec<ConversionRoute>) {
    for &(id, sources, target, summary) in EXPORTS {
        let schema = if sources == PDF {
            OptionSchema::new(vec![OptionField {
                key: "page_range",
                label: "Pages",
                description: "Blank exports every page.",
                kind: OptionKind::PageRange {
                    placeholder: "1-3, 5",
                    default: "",
                },
                visible_when: VisibilityCondition::Always,
                required: false,
            }])
        } else {
            OptionSchema::empty()
        };
        routes.push(ConversionRoute {
            id,
            sources,
            operation: OperationKind::Convert,
            target,
            engine: EngineTier::BuiltIn,
            required_encoders: &[],
            schema,
            summary,
            provider: RouteProvider::Viewer { target },
        });
    }
}

/// What each viewer export leaves behind.
pub(super) fn note(source: FormatId, target: FormatId) -> (&'static str, &'static str) {
    match (source, target) {
        (FormatId::Pdf, FormatId::PlainText) => (
            "Text layer only",
            "Layout and images are omitted; scanned pages need Recognize Text first.",
        ),
        (FormatId::Pdf, _) => ("No searchable text", "Each page becomes a picture."),
        (FormatId::Docx | FormatId::Odt | FormatId::Rtf, FormatId::Pdf) => (
            "Supported content only",
            "Page layout, headers, footers, footnotes and comments are excluded.",
        ),
        (_, FormatId::Pdf) => (
            "Values only",
            "Formulas, macros, formatting and charts are omitted.",
        ),
        (FormatId::Docx, FormatId::Zip) => (
            "Original media files",
            "Includes unused or hidden media, which may carry private metadata.",
        ),
        (FormatId::Docx, FormatId::Csv) => (
            "Tables only",
            "Merges are flattened and formula-like cells get a leading apostrophe.",
        ),
        (FormatId::Docx, _) => (
            "Layout is dropped",
            "Page layout, images, comments and revision history are excluded.",
        ),
        (FormatId::Xlsx | FormatId::Ods, _) => (
            "Active sheet values only",
            "Formulas, macros, formatting, charts and other sheets are omitted.",
        ),
        (_, FormatId::Xlsx) => (
            "Values only",
            "Delimited files carry no formulas or formatting.",
        ),
        _ => ("Values stay text", "No number or date types are guessed."),
    }
}
