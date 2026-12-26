//! `Convert From PDF` (#581). `omni-pane` runs these as background jobs from
//! the saved file.

use super::*;
use crate::pdf_raster::RasterFormat;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdfExportKind {
    Raster(RasterFormat),
    Images,
    Markdown,
    PdfA,
    Docx,
    Xlsx,
    Csv,
}

const PDF: &[FormatId] = &[FormatId::Pdf];
const DPI: &[(&str, &str)] = &[
    ("72", "72 DPI"),
    ("144", "144 DPI (2×)"),
    ("150", "150 DPI"),
    ("300", "300 DPI"),
    ("custom", "Custom"),
];

fn field(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    kind: OptionKind,
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind,
        visible_when: VisibilityCondition::Always,
        required: false,
    }
}

pub(super) fn pages() -> OptionField {
    field(
        "page_range",
        "Pages",
        "Blank exports every page.",
        OptionKind::PageRange {
            placeholder: "1-3, 5",
            default: "",
        },
    )
}

fn number(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    (min, max, default): (i64, i64, i64),
    unit: &'static str,
) -> OptionField {
    field(
        key,
        label,
        description,
        OptionKind::IntRange {
            min,
            max,
            step: 1,
            unit,
            default,
        },
    )
}

fn raster_schema(format: RasterFormat) -> OptionSchema {
    let mut fields = vec![
        pages(),
        field(
            "dpi",
            "Resolution",
            "Pixels per inch of the page.",
            OptionKind::EnumChoice {
                choices: DPI,
                default: "144",
            },
        ),
        OptionField {
            visible_when: VisibilityCondition::Equals {
                key: "dpi",
                value: "custom",
            },
            ..number(
                "custom_dpi",
                "Custom DPI",
                "Pages above 8192 px or 16.7 MP are refused.",
                (18, 1200, 200),
                "DPI",
            )
        },
    ];
    if matches!(format, RasterFormat::Jpeg | RasterFormat::WebP) {
        fields.push(number(
            "quality",
            "Quality",
            "Lower is smaller.",
            (50, 100, 90),
            "%",
        ));
    }
    if format != RasterFormat::Tiff {
        fields.push(field(
            "folder",
            "Into a Folder",
            "Write the pages into a new -pages folder.",
            OptionKind::Bool { default: false },
        ));
    }
    OptionSchema::new(fields)
}

pub(super) fn add(routes: &mut Vec<ConversionRoute>) {
    let mut push = |id, operation, target, kind, schema, summary| {
        routes.push(ConversionRoute {
            id,
            sources: PDF,
            operation,
            target,
            engine: EngineTier::BuiltIn,
            required_encoders: &[],
            schema,
            summary,
            provider: RouteProvider::PdfExport(kind),
        });
    };
    for (id, target, format, summary) in [
        (
            "pdf.png",
            FormatId::Png,
            RasterFormat::Png,
            "One PNG per page",
        ),
        (
            "pdf.jpeg",
            FormatId::Jpeg,
            RasterFormat::Jpeg,
            "One JPEG per page",
        ),
        (
            "pdf.webp",
            FormatId::WebP,
            RasterFormat::WebP,
            "One WebP per page",
        ),
        (
            "pdf.tiff",
            FormatId::Tiff,
            RasterFormat::Tiff,
            "All pages in one TIFF",
        ),
    ] {
        push(
            id,
            OperationKind::Convert,
            target,
            PdfExportKind::Raster(format),
            raster_schema(format),
            summary,
        );
    }
    push(
        "pdf.images",
        OperationKind::ExtractImages,
        FormatId::Png,
        PdfExportKind::Images,
        OptionSchema::new(vec![
            pages(),
            number(
                "min_dimension",
                "Smallest Image",
                "Images narrower or shorter than this are skipped.",
                (1, 4096, crate::pdf_extract::DEFAULT_MIN_DIMENSION as i64),
                "px",
            ),
        ]),
        "Embedded images at their own resolution, in an -images folder",
    );
    push(
        "pdf.markdown",
        OperationKind::Convert,
        FormatId::Markdown,
        PdfExportKind::Markdown,
        OptionSchema::new(vec![pages()]),
        "Headings, lists, links and tables as Markdown",
    );
    push(
        "pdf.docx",
        OperationKind::Convert,
        FormatId::Docx,
        PdfExportKind::Docx,
        OptionSchema::new(vec![
            pages(),
            field(
                "images",
                "Include Images",
                "Place the page images inline.",
                OptionKind::Bool { default: true },
            ),
        ]),
        "Editable Word document with headings, lists and tables",
    );
    for (id, target, kind, label, summary) in [
        (
            "pdf.xlsx",
            FormatId::Xlsx,
            PdfExportKind::Xlsx,
            "One Sheet",
            "Detected tables as an Excel workbook",
        ),
        (
            "pdf.csv",
            FormatId::Csv,
            PdfExportKind::Csv,
            "One File",
            "Detected tables as CSV",
        ),
    ] {
        push(
            id,
            OperationKind::Convert,
            target,
            kind,
            OptionSchema::new(vec![
                pages(),
                field(
                    "combine",
                    label,
                    "Put every table together instead of one each.",
                    OptionKind::Bool { default: false },
                ),
            ]),
            summary,
        );
    }
    push(
        "pdf.pdfa",
        OperationKind::ArchivePdf,
        FormatId::Pdf,
        PdfExportKind::PdfA,
        OptionSchema::empty(),
        "Archival PDF/A-2b copy, checked before it is saved",
    );
}

pub(super) fn note(kind: PdfExportKind) -> (&'static str, &'static str) {
    match kind {
        PdfExportKind::Raster(_) => ("No searchable text", "Each page becomes a picture."),
        PdfExportKind::Markdown => (
            "Reflowed text",
            "Structure is inferred from the layout; images and page design are left out.",
        ),
        PdfExportKind::PdfA => (
            "Structurally checked",
            "Scripts, multimedia and attachments are removed; this is not a full ISO validation.",
        ),
        PdfExportKind::Docx => (
            "Reflowed document",
            "Complex fixed-page layouts, headers, fonts and exact positions are not reproduced.",
        ),
        PdfExportKind::Xlsx | PdfExportKind::Csv => (
            "Tables only",
            "Tables are detected from rules and alignment; check them against the PDF.",
        ),
        PdfExportKind::Images => (
            "Images only",
            "Vector drawings and text are not images; JPEGs are copied as stored.",
        ),
    }
}
