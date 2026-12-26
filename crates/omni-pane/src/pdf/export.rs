//! Local exports run against the already open PDFium document. The worker
//! never edits it. Page assembly and rotation use a new document.
use super::*;
use omni_core::{media_transforms::PDF_EXPORT_PAGE_CAP, pdf_export::publish_copy};
use std::io::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Format {
    Pdf,
    Rotate,
    Merge,
    Png,
    Jpeg,
    Text,
    Notes,
    Recognize,
    OcrText,
    Searchable,
    OcrMarkdown,
}

impl Format {
    pub(super) fn description(self) -> &'static str {
        match self {
            Self::Pdf => {
                "PDF in the listed order. Forms, links, signatures and bookmarks may be lost."
            }
            Self::Rotate => {
                "PDF rotated 90° clockwise. Forms, links, signatures and bookmarks may be lost."
            }
            Self::Merge => {
                "Choose another PDF to append. Forms, links, signatures and bookmarks may be lost."
            }
            Self::Png => "One PNG per page at 2×. No searchable text.",
            Self::Jpeg => "One lossy JPEG per page at 2×, quality 90. No searchable text.",
            Self::Text => {
                "Text layer only, separated by page breaks. Layout and images are omitted."
            }
            Self::Recognize | Self::OcrText | Self::OcrMarkdown | Self::Searchable => {
                "Recognized on this Mac with Vision, one page at a time. Review before saving."
            }
            Self::Notes => {
                "Annotation comments as Markdown. No drawings, form values or page images."
            }
        }
    }
}

pub(super) enum Output {
    Saved(String),
    Review(Arc<ocr::Review>),
}

pub(super) struct Export {
    pub review: Option<Arc<ocr::Review>>,
    pub source: PathBuf,
    /// Where the output lands; `None` is beside `source`.
    pub folder: Option<PathBuf>,
    pub stamp: Stamp,
    pub pages: Vec<u32>,
    pub format: Format,
    pub append: Option<PathBuf>,
    /// Local macOS Quartz filter (#441) applied to plain PDF copies; `None`
    /// exports the pages as-is. Never touches the source document.
    pub filter: Option<omni_core::quartz_filters::QuartzFilter>,
    pub cancel: Arc<AtomicBool>,
    pub written: Arc<Mutex<Vec<PathBuf>>>,
}

pub(super) fn unprotected(doc: &PdfDocument<'_>) -> bool {
    matches!(
        doc.permissions().security_handler_revision(),
        Ok(PdfSecurityHandlerRevision::Unprotected)
    )
}

impl Export {
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err("Export cancelled".into());
        }
        if !self.stamp.exists || self.stamp.changed_from(&Stamp::read(&self.source)) {
            return Err("PDF changed on disk. Reload before exporting.".into());
        }
        Ok(())
    }

    fn write(
        &self,
        suffix: &str,
        encode: impl FnOnce(&mut fs::File) -> Result<(), String>,
    ) -> Result<PathBuf, String> {
        let mut file_name = self
            .source
            .file_stem()
            .ok_or("Missing PDF name")?
            .to_os_string();
        file_name.push(suffix);
        let requested = match &self.folder {
            Some(folder) => folder.join(file_name),
            None => self.source.with_file_name(file_name),
        };
        let path = publish_copy(&requested, |file| {
            encode(file)?;
            self.check()
        })?;
        self.written
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.clone());
        Ok(path)
    }

    /// Recognize the pages one at a time, so only one raster is alive.
    /// `progress` hears each page before it starts.
    pub(super) async fn recognize(
        &self,
        doc: &PdfDocHandle,
        options: &ocr::Options,
        progress: &dyn Fn(usize, usize),
    ) -> Result<Output, String> {
        if self.pages.is_empty() {
            return Err("Select pages to recognize".into());
        }
        if !options.languages.is_empty() {
            omni_core::pdf_ocr::validate_languages(
                &options.languages,
                &ocr::supported_languages()?,
            )?;
        }
        let mut scans = Vec::new();
        for (done, &index) in self.pages.iter().enumerate() {
            self.check()?;
            progress(done + 1, self.pages.len());
            let prepared = doc.prepare_scan(index, options.mode).await?;
            self.check()?;
            if let ocr::Prepared::Raster { png, native } = prepared {
                scans.push(ocr::recognize(index, &png, &options.languages, native)?);
            }
        }
        self.check()?;
        if scans.is_empty() {
            return Err(
                "Every page already has text · choose Mixed or Re-OCR to recognize anyway".into(),
            );
        }
        if scans.iter().all(|scan| scan.text().is_empty()) {
            return Err("No text recognized".into());
        }
        Ok(Output::Review(Arc::new(ocr::Review {
            pages: self.pages.clone(),
            mode: options.mode,
            scans,
        })))
    }

    pub(super) fn run(&self, pdfium: &Pdfium, doc: &PdfDocument<'_>) -> Result<Output, String> {
        self.check()?;
        if !unprotected(doc) {
            return Err("Protected PDF is view only".into());
        }
        // OCR exports stream any length; the rest stay batched.
        let ocr = matches!(
            self.format,
            Format::OcrText | Format::OcrMarkdown | Format::Searchable
        );
        if self.pages.is_empty()
            || (!ocr && self.pages.len() > PDF_EXPORT_PAGE_CAP)
            || self
                .pages
                .iter()
                .any(|&i| i >= u32::from(doc.pages().len()))
        {
            return Err("Invalid page selection".into());
        }
        if let Some(filter) = &self.filter {
            if self.format != Format::Pdf {
                return Err("Quartz filters only apply to plain PDF copies".into());
            }
            return self.quartz_copy(filter);
        }
        let saved = match self.format {
            Format::Recognize => return Err("Review scans before exporting".into()),
            Format::OcrText | Format::OcrMarkdown => {
                let review = self.review()?;
                let pages = review.pages_of_lines();
                let (suffix, text) = if self.format == Format::OcrMarkdown {
                    ("-ocr.md", omni_core::pdf_ocr::markdown(&pages))
                } else {
                    ("-ocr.txt", omni_core::pdf_ocr::plain_text(&pages))
                };
                let path = self.write(suffix, |file| {
                    file.write_all(text.as_bytes()).map_err(|e| e.to_string())
                })?;
                Ok(format!("Saved {}", name(&path)))
            }
            Format::Searchable => self.searchable(pdfium, doc),
            Format::Pdf | Format::Rotate | Format::Merge => self.pdf_copy(pdfium, doc),
            Format::Png | Format::Jpeg => self.images(doc),
            Format::Text | Format::Notes => self.extract(doc),
        }?;
        Ok(Output::Saved(saved))
    }

    /// Quartz-filtered copy (#441): re-renders the selected pages through the
    /// filter off the main thread into a published sibling. The source is
    /// only ever read. Runs on the PDF worker via `publish_copy`, so a
    /// cancelled run never links a copy.
    fn quartz_copy(
        &self,
        filter: &omni_core::quartz_filters::QuartzFilter,
    ) -> Result<Output, String> {
        let path = self.write(
            &omni_core::quartz_filters::export_suffix(&filter.name),
            |file| {
                omni_core::quartz_filters::apply_filter_to_file(
                    &filter.path,
                    &self.source,
                    file,
                    &self.pages,
                    || self.cancel.load(Ordering::Relaxed),
                )
            },
        )?;
        Ok(Output::Saved(format!(
            "Saved {} · {} pages",
            name(&path),
            self.pages.len()
        )))
    }

    fn review(&self) -> Result<&ocr::Review, String> {
        self.review
            .as_deref()
            .filter(|review| review.pages == self.pages)
            .ok_or_else(|| "Review these pages before exporting".into())
    }

    /// The pages with their text layers. The whole document in order is kept
    /// as it is, bookmarks and links included; a selection is copied.
    fn searchable(&self, pdfium: &Pdfium, doc: &PdfDocument<'_>) -> Result<String, String> {
        let review = self.review()?;
        let count = self.pages.len();
        let whole = count == usize::from(doc.pages().len())
            && self.pages.iter().copied().eq(0..count as u32);
        let bytes = if whole {
            doc.save_to_bytes().map_err(|_| "Cannot write PDF")?
        } else {
            let mut copy = pdfium.create_new_pdf().map_err(|_| "Cannot create PDF")?;
            for (index, &page) in self.pages.iter().enumerate() {
                self.check()?;
                copy.pages_mut()
                    .copy_page_from_document(doc, page as u16, index as u16)
                    .map_err(|_| format!("Cannot copy page {}", page + 1))?;
            }
            copy.save_to_bytes().map_err(|_| "Cannot write PDF")?
        };
        let spans: Vec<_> = review
            .scans
            .iter()
            .filter_map(|scan| {
                let index = self.pages.iter().position(|&p| p == scan.page)?;
                Some((index, scan.spans(review.mode)))
            })
            .collect();
        let layered = omni_core::pdf_ocr::add_text_layer(&bytes, &spans, &|| self.check())?;
        let path = self.write("-searchable.pdf", |file| {
            file.write_all(&layered).map_err(|e| e.to_string())
        })?;
        Ok(format!("Saved {} · {count} pages", name(&path)))
    }

    fn pdf_copy(&self, pdfium: &Pdfium, doc: &PdfDocument<'_>) -> Result<String, String> {
        let mut copy = pdfium.create_new_pdf().map_err(|_| "Cannot create PDF")?;
        for (index, &page) in self.pages.iter().enumerate() {
            self.check()?;
            copy.pages_mut()
                .copy_page_from_document(doc, page as u16, index as u16)
                .map_err(|_| format!("Cannot copy page {}", page + 1))?;
            if self.format == Format::Rotate {
                use PdfPageRenderRotation::*;
                let mut page = copy
                    .pages()
                    .get(index as u16)
                    .map_err(|_| "Cannot read copied page")?;
                let rotation = match page.rotation().map_err(|_| "Invalid page rotation")? {
                    None => Degrees90,
                    Degrees90 => Degrees180,
                    Degrees180 => Degrees270,
                    Degrees270 => None,
                };
                page.set_rotation(rotation);
            }
        }
        let mut count = self.pages.len();
        if self.format == Format::Merge {
            let path = self.append.as_ref().ok_or("Choose a PDF to append")?;
            let stamp = Stamp::read(path);
            if !path.is_file() {
                return Err("Choose a regular PDF file".into());
            }
            let other = pdfium
                .load_pdf_from_file(path, None)
                .map_err(format_pdfium_open_error)?;
            if !unprotected(&other) || other.pages().is_empty() {
                return Err("Choose an unprotected, nonempty PDF".into());
            }
            count += other.pages().len() as usize;
            if count > PDF_EXPORT_PAGE_CAP {
                return Err(format!("Merge up to {PDF_EXPORT_PAGE_CAP} pages in total"));
            }
            copy.pages_mut()
                .append(&other)
                .map_err(|_| "Cannot append PDF")?;
            if stamp.changed_from(&Stamp::read(path)) {
                return Err("Second PDF changed on disk".into());
            }
        }
        if copy.pages().len() as usize != count {
            return Err("Incomplete PDF copy".into());
        }
        self.check()?;
        let suffix = match self.format {
            Format::Rotate => "-rotated.pdf",
            Format::Merge => "-merged.pdf",
            _ => "-pages.pdf",
        };
        let path = self.write(suffix, |file| {
            copy.save_to_writer(file)
                .map_err(|_| "Cannot write PDF".to_string())
        })?;
        Ok(format!("Saved {} · {count} pages", name(&path)))
    }

    fn images(&self, doc: &PdfDocument<'_>) -> Result<String, String> {
        const ENCODE_THREADS: usize = 4;
        /// Pages held at once stay near 100 MB even at the 16 MP page cap.
        const RASTER_PIXEL_BUDGET: u64 = 24_000_000;
        let png = self.format == Format::Png;
        let ext = if png { "png" } else { "jpg" };
        let mut first = None;
        let mut saved = 0usize;
        let mut stop: Option<(String, u32)> = None;
        let mut at = 0;
        while at < self.pages.len() && stop.is_none() {
            // Raster a window of pages on the worker, then encode them side
            // by side: the encoder, not pdfium, is the slow half of a PNG
            // batch, and it runs off the engine thread.
            let mut batch: Vec<(u32, RgbaImage)> = Vec::new();
            let mut budget = 0u64;
            while at < self.pages.len() && batch.len() < ENCODE_THREADS {
                let index = self.pages[at];
                let image = (|| {
                    self.check()?;
                    let size = doc
                        .pages()
                        .page_size(index as u16)
                        .map_err(|_| "Cannot read page dimensions")?;
                    let (w, h) = (
                        (size.width().value * 2.).round().max(1.) as u32,
                        (size.height().value * 2.).round().max(1.) as u32,
                    );
                    if w > 8192 || h > 8192 || w * h > 16_777_216 {
                        return Err("Page too large for 2× export".to_owned());
                    }
                    let mut raster = raster_page_in_worker(doc, index, w, h)?;
                    for px in raster.bgra.chunks_exact_mut(4) {
                        px.swap(0, 2);
                    }
                    RgbaImage::from_raw(raster.width, raster.height, raster.bgra)
                        .ok_or_else(|| "Invalid raster".to_owned())
                })();
                match image {
                    Ok(image) => {
                        let pixels = u64::from(image.width()) * u64::from(image.height());
                        if !batch.is_empty() && budget + pixels > RASTER_PIXEL_BUDGET {
                            break;
                        }
                        budget += pixels;
                        batch.push((index, image));
                        at += 1;
                    }
                    Err(e) => {
                        stop = Some((e, index));
                        break;
                    }
                }
            }
            let encoded = Self::encode_batch(&batch, png);
            for ((index, _), bytes) in batch.iter().zip(encoded) {
                let written = bytes.and_then(|bytes| {
                    self.write(&format!("-page-{}.{ext}", index + 1), |file| {
                        let mut writer = std::io::BufWriter::new(file);
                        writer.write_all(&bytes).map_err(|e| e.to_string())?;
                        writer.flush().map_err(|e| e.to_string())
                    })
                });
                match written {
                    Ok(path) => {
                        saved += 1;
                        first.get_or_insert(path);
                    }
                    Err(e) => {
                        stop = Some((e, *index));
                        break;
                    }
                }
            }
        }
        if let Some((e, index)) = stop {
            return Err(format!(
                "{e} · {saved}/{} saved, stopped at page {}",
                self.pages.len(),
                index + 1
            ));
        }
        if self.pages.len() == 1 {
            return Ok(format!("Saved {}", name(&first.unwrap())));
        }
        Ok(format!(
            "Saved {} images starting with {}",
            self.pages.len(),
            name(&first.unwrap())
        ))
    }

    /// Encode each page's pixels on its own thread; pages write to disk in
    /// page order afterwards, so failures surface exactly where the
    /// per-page loop surfaced them.
    fn encode_batch(batch: &[(u32, RgbaImage)], png: bool) -> Vec<Result<Vec<u8>, String>> {
        std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .iter()
                .map(|(_, image)| {
                    scope.spawn(move || -> Result<Vec<u8>, String> {
                        let mut bytes = Vec::new();
                        if png {
                            use image::codecs::png::{CompressionType, FilterType, PngEncoder};
                            // Fast compression keeps the batch off the
                            // deflate slow path; the Up filter still suits
                            // page-shaped content.
                            image::DynamicImage::ImageRgba8(image.clone())
                                .write_with_encoder(PngEncoder::new_with_quality(
                                    &mut bytes,
                                    CompressionType::Fast,
                                    FilterType::Up,
                                ))
                                .map_err(|e| e.to_string())?;
                        } else {
                            let rgb = image::DynamicImage::ImageRgba8(image.clone()).into_rgb8();
                            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
                                .encode_image(&rgb)
                                .map_err(|e| e.to_string())?;
                        }
                        Ok(bytes)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err("Encoder thread stopped".to_owned()))
                })
                .collect()
        })
    }

    fn extract(&self, doc: &PdfDocument<'_>) -> Result<String, String> {
        let notes = self.format == Format::Notes;
        let mut output = String::new();
        let mut with_content = 0;
        for (i, &index) in self.pages.iter().enumerate() {
            self.check()?;
            let page = doc
                .pages()
                .get(index as u16)
                .map_err(|_| format!("Cannot read page {}", index + 1))?;
            if notes {
                let mut found = false;
                if page.annotations().len() > 10_000 {
                    return Err("Too many annotations on one page".into());
                }
                for id in page.annotations().as_range() {
                    let annotation = page
                        .annotations()
                        .get(id)
                        .map_err(|_| "Cannot read annotation")?;
                    if matches!(
                        annotation.annotation_type(),
                        PdfPageAnnotationType::Widget | PdfPageAnnotationType::XfaWidget
                    ) {
                        continue;
                    }
                    if let Some(contents) = annotation.contents().filter(|s| !s.trim().is_empty()) {
                        if !found {
                            output.push_str(&format!("## Page {}\n\n", index + 1));
                            found = true;
                            with_content += 1;
                        }
                        // Indented code keeps untrusted HTML and remote images inert.
                        for line in contents.lines() {
                            output.push_str("    ");
                            output.push_str(line);
                            output.push('\n');
                        }
                        output.push('\n');
                    }
                    if output.len() > 16 * 1024 * 1024 {
                        return Err("Annotation export exceeds 16 MiB".into());
                    }
                }
            } else {
                if i > 0 {
                    output.push_str("\n\x0c\n");
                }
                let text = page.text().map_err(|_| "Cannot read text layer")?;
                if text.len() > 1_000_000 {
                    return Err("Text layer too large".into());
                }
                let body = text.all();
                if !body.trim().is_empty() {
                    with_content += 1;
                }
                output.push_str(&body);
                if output.len() > 16 * 1024 * 1024 {
                    return Err("Text export exceeds 16 MiB".into());
                }
            }
        }
        if with_content == 0 {
            return Err(if notes {
                "No annotation comments on these pages"
            } else {
                "No text layer on these pages"
            }
            .into());
        }
        let suffix = if notes {
            "-annotations.md"
        } else {
            "-text.txt"
        };
        let path = self.write(suffix, |f| {
            f.write_all(output.as_bytes()).map_err(|e| e.to_string())
        })?;
        Ok(format!(
            "Saved {} · content on {with_content}/{} pages",
            name(&path),
            self.pages.len()
        ))
    }
}
