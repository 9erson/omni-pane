//! The worker's half of stamping: previews and exported copies.

use super::super::*;
use omni_core::pdf_stamp::{
    AsPage, PageLabelRange, Rewrite, apply, apply_preview, read_page_labels,
};

pub(in super::super) enum Request {
    /// Page `page` of `count` as it would look stamped, rendered alone.
    Preview {
        doc_id: u64,
        page: u32,
        count: usize,
        size: (u32, u32),
        rewrite: Rewrite,
        reply: oneshot::Sender<Result<RasterBitmap, String>>,
    },
    ReadLabels {
        doc_id: u64,
        reply: oneshot::Sender<Result<Vec<PageLabelRange>, String>>,
    },
    Copy {
        doc_id: u64,
        source: PathBuf,
        rewrite: Rewrite,
        reply: oneshot::Sender<Result<PathBuf, String>>,
    },
}

impl Request {
    pub(in super::super) fn run(self, pdfium: &Pdfium, docs: &HashMap<u64, PdfDocument<'_>>) {
        let open = |id: u64| {
            docs.get(&id)
                .ok_or_else(|| "PDF document closed".to_owned())
        };
        match self {
            Self::Preview {
                doc_id,
                page,
                count,
                size,
                rewrite,
                reply,
            } => {
                // A superseded preview has nobody waiting.
                if reply.is_canceled() {
                    return;
                }
                let result =
                    open(doc_id).and_then(|doc| preview(pdfium, doc, page, count, size, &rewrite));
                let _ = reply.send(result);
            }
            Self::ReadLabels { doc_id, reply } => {
                let result = open(doc_id).and_then(|doc| {
                    let bytes = doc
                        .save_to_bytes()
                        .map_err(|_| "Cannot serialize the PDF")?;
                    read_page_labels(&bytes)
                });
                let _ = reply.send(result);
            }
            Self::Copy {
                doc_id,
                source,
                rewrite,
                reply,
            } => {
                let result = open(doc_id).and_then(|doc| copy(doc, &source, &rewrite));
                let _ = reply.send(result);
            }
        }
    }
}

fn preview(
    pdfium: &Pdfium,
    doc: &PdfDocument<'_>,
    page: u32,
    count: usize,
    (width, height): (u32, u32),
    rewrite: &Rewrite,
) -> Result<RasterBitmap, String> {
    const FAILED: &str = "Cannot preview this page";
    let index = u16::try_from(page).map_err(|_| FAILED)?;
    let mut single = pdfium.create_new_pdf().map_err(|_| FAILED)?;
    single
        .pages_mut()
        .copy_page_from_document(doc, index, 0)
        .map_err(|_| FAILED)?;
    let bytes = single.save_to_bytes().map_err(|_| FAILED)?;
    let stamped = apply_preview(
        &bytes,
        rewrite,
        AsPage {
            index: page as usize,
            count,
        },
    )?;
    let stamped = pdfium
        .load_pdf_from_byte_vec(stamped, None)
        .map_err(|_| FAILED)?;
    raster_page_in_worker(&stamped, 0, width, height)
}

fn copy(doc: &PdfDocument<'_>, source: &Path, rewrite: &Rewrite) -> Result<PathBuf, String> {
    let bytes = doc
        .save_to_bytes()
        .map_err(|_| "Cannot serialize the PDF")?;
    let output = apply(&bytes, rewrite)?;
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Missing file name")?;
    publish_copy(
        &source.with_file_name(format!("{stem}-{}.pdf", rewrite.suffix())),
        |file| io::Write::write_all(file, &output).map_err(|e| e.to_string()),
    )
}
