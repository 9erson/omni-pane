//! Scan-only OCR. Recognition stays on device and the exact reviewed lines
//! drive both exports. Input images stay in memory.
use super::*;

pub(super) struct Line {
    text: String,
    confidence: f32,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

pub(super) struct Scan {
    pub page: u32,
    lines: Vec<Line>,
    upright: bool,
}

impl Scan {
    pub fn summary(&self) -> String {
        if self.lines.is_empty() {
            return "No text recognized".into();
        }
        let mean =
            self.lines.iter().map(|line| line.confidence).sum::<f32>() / self.lines.len() as f32;
        format!("English · {:.0}% mean confidence", mean * 100.)
    }

    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn searchable(&self) -> bool {
        // The built-in Helvetica font cannot safely round-trip arbitrary Unicode.
        self.upright && self.lines.iter().all(|line| line.text.is_ascii())
    }

    pub fn add_layer(&self, copy: &mut PdfDocument<'_>, index: u16) -> Result<(), String> {
        if !self.searchable() {
            return Err("Use TXT for rotated pages or non-ASCII text".into());
        }
        let font = copy.fonts_mut().helvetica();
        let mut page = copy
            .pages()
            .get(index)
            .map_err(|_| "Cannot open copied page")?;
        page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
        let (width, height) = (page.width().value, page.height().value);
        for line in &self.lines {
            let mut object = page
                .objects_mut()
                .create_text_object(
                    PdfPoints::new(0.),
                    PdfPoints::new(0.),
                    &line.text,
                    font,
                    PdfPoints::new((line.height * height).max(1.)),
                )
                .map_err(|_| "Cannot add OCR text")?;
            let advance = object.width().map_err(|_| "Cannot measure OCR line")?.value;
            if advance > 0. && line.width > 0. {
                object
                    .scale(line.width * width / advance, 1.)
                    .map_err(|_| "Cannot fit OCR line")?;
            }
            object
                .translate(
                    PdfPoints::new(line.x * width),
                    PdfPoints::new(line.y * height),
                )
                .map_err(|_| "Cannot position OCR line")?;
            object
                .as_text_object_mut()
                .ok_or("Cannot access OCR text")?
                .set_render_mode(PdfPageTextRenderMode::Invisible)
                .map_err(|_| "Cannot hide OCR layer")?;
        }
        page.regenerate_content()
            .map_err(|_| "Cannot save OCR layer".into())
    }
}

pub(super) fn prepare(doc: &PdfDocument<'_>, index: u32) -> Result<(Vec<u8>, bool), String> {
    if !export::unprotected(doc) || index >= u32::from(doc.pages().len()) {
        return Err("Cannot recognize a missing or protected page".into());
    }
    let page = doc
        .pages()
        .get(index as u16)
        .map_err(|_| "Cannot read scan")?;
    if page.text().map_err(|_| "Cannot inspect text layer")?.len() > 0 {
        return Err(format!(
            "Page {} already contains text. Select only scanned pages.",
            index + 1
        ));
    }
    let upright = matches!(page.rotation(), Ok(PdfPageRenderRotation::None));
    let (w, h) = target_raster_dimensions(
        page.width().value as f64,
        page.height().value as f64,
        2.,
        1.,
    );
    drop(page);
    let mut raster = raster_page_in_worker(doc, index, w, h)?;
    for pixel in raster.bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    use image::ImageEncoder;
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            &raster.bgra,
            raster.width,
            raster.height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| "Cannot prepare scan")?;
    Ok((png, upright))
}

pub(super) fn recognize(index: u32, png: &[u8], upright: bool) -> Result<Scan, String> {
    Ok(Scan {
        page: index,
        lines: vision(png)?,
        upright,
    })
}

#[cfg(target_os = "macos")]
#[link(name = "Vision", kind = "framework")]
unsafe extern "C" {}

#[cfg(target_os = "macos")]
fn vision(png: &[u8]) -> Result<Vec<Line>, String> {
    use objc2::{
        class, msg_send,
        rc::{Allocated, Retained, autoreleasepool},
        runtime::AnyObject,
    };
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSError, NSRect, NSString};
    // SAFETY: VNImageRequestHandler and VNRecognizeTextRequest use their
    // synchronous Objective-C APIs. Objects stay on the worker and are
    // retained through performRequests. Only owned Rust values leave the pool.
    autoreleasepool(|_| unsafe {
        let data = NSData::with_bytes(png);
        let options = NSDictionary::<NSString, AnyObject>::new();
        let allocated: Allocated<AnyObject> = msg_send![class!(VNImageRequestHandler), alloc];
        let handler: Retained<AnyObject> =
            msg_send![allocated, initWithData: &*data, options: &*options];
        let request: Retained<AnyObject> = msg_send![class!(VNRecognizeTextRequest), new];
        let language = NSString::from_str("en-US");
        let languages = NSArray::from_slice(&[&*language]);
        let _: () = msg_send![&*request, setRecognitionLanguages: &*languages];
        let requests = NSArray::from_slice(&[&*request]);
        let ok: bool = msg_send![&*handler, performRequests: &*requests, error: std::ptr::null_mut::<*mut NSError>()];
        if !ok {
            return Err("Vision could not recognize this page".into());
        }
        let observations: Option<Retained<NSArray<AnyObject>>> = msg_send![&*request, results];
        let observations = observations.ok_or("No OCR results")?;
        if observations.count() > 2000 {
            return Err("Too many lines on one scan".into());
        }
        let mut lines = Vec::new();
        let mut bytes = 0;
        for observation in observations.iter() {
            let candidates: Retained<NSArray<AnyObject>> =
                msg_send![&*observation, topCandidates: 1usize];
            let Some(candidate) = candidates.firstObject() else {
                continue;
            };
            let string: Retained<NSString> = msg_send![&*candidate, string];
            let text = string.to_string();
            bytes += text.len();
            if bytes > 1024 * 1024 {
                return Err("OCR result exceeds 1 MiB per page".into());
            }
            if text.trim().is_empty() {
                continue;
            }
            let confidence: f32 = msg_send![&*candidate, confidence];
            let bounds: NSRect = msg_send![&*observation, boundingBox];
            lines.push(Line {
                text,
                confidence,
                x: bounds.origin.x as f32,
                y: bounds.origin.y as f32,
                height: bounds.size.height as f32,
                width: bounds.size.width as f32,
            });
        }
        Ok(lines)
    })
}

#[cfg(not(target_os = "macos"))]
fn vision(_: &[u8]) -> Result<Vec<Line>, String> {
    Err("Local OCR requires macOS Vision".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn reviewed_text_survives_unicode_and_rotation_when_pdf_is_unavailable() {
        let line = |text: &str, confidence| Line {
            text: text.into(),
            confidence,
            x: 0.,
            y: 0.,
            width: 0.5,
            height: 0.05,
        };
        let mut scan = Scan {
            page: 0,
            lines: vec![line("one", 0.75), line("two", 0.95)],
            upright: true,
        };
        assert!(scan.searchable());
        assert_eq!(scan.summary(), "English · 85% mean confidence");
        scan.upright = false;
        assert!(!scan.searchable());
        scan.upright = true;
        scan.lines.push(line("café", 1.));
        assert!(!scan.searchable());
        assert_eq!(scan.text(), "one\ntwo\ncafé");
    }
}
