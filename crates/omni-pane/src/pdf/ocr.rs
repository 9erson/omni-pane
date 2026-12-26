//! Local OCR. Recognition stays on device and the exact reviewed lines drive
//! every export. Pages are rastered and recognized one at a time.
use super::*;
use omni_core::pdf_ocr::{OcrPageMode, PageFacts, Span, displayed, language_name, over_native};
use omni_core::pdf_stamp::PageFrame;

/// What to recognize and in which languages.
#[derive(Clone, Debug, Default)]
pub(super) struct Options {
    pub mode: OcrPageMode,
    /// BCP-47 tags in priority order; empty detects the language.
    pub languages: Vec<String>,
}

/// A recognized box: `[x, y, width, height]` fractions of the displayed page.
type Area = [f64; 4];

struct Line {
    text: String,
    confidence: f32,
    /// Words (with their trailing spaces) and where each sits.
    words: Vec<(String, Area)>,
}

pub(super) struct Scan {
    pub page: u32,
    lines: Vec<Line>,
    /// Dominant language of the recognized text, as a BCP-47 tag.
    language: Option<String>,
    /// Text the page already had, which the layer must not repeat.
    native: Vec<Area>,
}

impl Scan {
    fn confidence(&self) -> impl Iterator<Item = f32> {
        self.lines.iter().map(|line| line.confidence)
    }

    pub fn summary(&self) -> String {
        match mean(self.confidence()) {
            None => "No text recognized".into(),
            Some(mean) => match &self.language {
                Some(tag) => format!("{} · {mean:.0}% mean confidence", language_name(tag)),
                None => format!("{mean:.0}% mean confidence"),
            },
        }
    }

    pub fn lines(&self) -> Vec<&str> {
        self.lines.iter().map(|line| line.text.as_str()).collect()
    }

    pub fn text(&self) -> String {
        self.lines().join("\n")
    }

    /// The words for the Searchable PDF text layer.
    pub fn spans(&self, mode: OcrPageMode) -> Vec<Span> {
        self.lines
            .iter()
            .flat_map(|line| &line.words)
            .map(|(text, [x, y, width, height])| Span {
                text: text.clone(),
                x: *x,
                y: *y,
                width: *width,
                height: *height,
            })
            // Re-OCR is the explicit request to lay text over everything.
            .filter(|span| mode == OcrPageMode::ForceAll || !over_native(span, &self.native))
            .collect()
    }
}

/// Mean of the confidences, as a percentage.
fn mean(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, count) = values.fold((0., 0u32), |(sum, n), v| (sum + v, n + 1));
    (count > 0).then(|| sum / count as f32 * 100.)
}

/// One finished recognition run over `pages`.
pub(super) struct Review {
    /// Every requested page; exports keep them all.
    pub pages: Vec<u32>,
    pub mode: OcrPageMode,
    /// The recognized ones, in request order.
    pub scans: Vec<Scan>,
}

impl Review {
    pub fn summary(&self, chosen: &[String]) -> String {
        let mut languages: Vec<String> = Vec::new();
        for tag in self.scans.iter().filter_map(|scan| scan.language.as_ref()) {
            let name = language_name(tag);
            if !languages.contains(&name) {
                languages.push(name);
            }
        }
        let skipped = self.pages.len() - self.scans.len();
        let pages = match self.scans.len() {
            1 => "1 page".into(),
            n => format!("{n} pages"),
        };
        let mut parts = vec![format!("{pages} recognized")];
        if skipped > 0 {
            parts.push(format!("{skipped} with existing text skipped"));
        }
        if let Some(mean) = mean(self.scans.iter().flat_map(Scan::confidence)) {
            parts.push(format!("{mean:.0}% mean confidence"));
        }
        parts.push(if chosen.is_empty() {
            "Auto-Detect".into()
        } else {
            let chosen: Vec<_> = chosen.iter().map(|t| language_name(t)).collect();
            chosen.join(", ")
        });
        if !languages.is_empty() {
            parts.push(format!("Detected {}", languages.join(", ")));
        }
        parts.join(" · ")
    }

    /// `(page, lines)` of every recognized page, for text exports.
    pub fn pages_of_lines(&self) -> Vec<(u32, Vec<&str>)> {
        self.scans
            .iter()
            .map(|scan| (scan.page, scan.lines()))
            .collect()
    }
}

pub(super) enum Prepared {
    /// The page mode leaves this page alone.
    Skipped,
    Raster {
        png: Vec<u8>,
        /// Where the page's own text sits.
        native: Vec<Area>,
    },
}

/// Images and Form XObjects (which scanners also use) as a share of the page.
fn image_coverage(page: &PdfPage<'_>, width: f64, height: f64) -> f64 {
    let covered: f64 = page
        .objects()
        .iter()
        .filter(|object| {
            matches!(
                object.object_type(),
                PdfPageObjectType::Image | PdfPageObjectType::XObjectForm
            )
        })
        .filter_map(|object| object.bounds().ok())
        .map(|bounds| {
            let (l, b, r, t) = box_points(&bounds.to_rect());
            (r - l).abs() * (t - b).abs()
        })
        .sum();
    (covered / (width * height).max(1.)).min(1.)
}

pub(super) fn prepare(
    doc: &PdfDocument<'_>,
    index: u32,
    mode: OcrPageMode,
) -> Result<Prepared, String> {
    if !export::unprotected(doc) || index >= u32::from(doc.pages().len()) {
        return Err("Cannot recognize a missing or protected page".into());
    }
    let page = doc
        .pages()
        .get(index as u16)
        .map_err(|_| "Cannot read scan")?;
    let (width, height) = (page.width().value as f64, page.height().value as f64);
    let (l, b, r, t) = markup::visible_box(&page)?;
    let frame = PageFrame {
        bounds: [l, b, r, t],
        quarters: page.rotation().map(rotation_quarters).unwrap_or(0) as u8,
    };
    let text = page.text().map_err(|_| "Cannot inspect text layer")?;
    let mut facts = PageFacts {
        image_coverage: image_coverage(&page, width, height),
        ..Default::default()
    };
    let mut native = Vec::new();
    for c in text.chars().iter() {
        if c.unicode_char().is_none_or(char::is_whitespace) {
            continue;
        }
        facts.native_chars += 1;
        if let Ok(rect) = c.loose_bounds() {
            let (l, b, r, t) = box_points(&rect);
            native.push(displayed(frame, [l, b, r, t]));
        }
    }
    if !mode.recognizes(facts) {
        return Ok(Prepared::Skipped);
    }
    let (w, h) = target_raster_dimensions(width, height, 2., 1.);
    drop(text);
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
    Ok(Prepared::Raster { png, native })
}

pub(super) fn recognize(
    index: u32,
    png: &[u8],
    languages: &[String],
    native: Vec<Area>,
) -> Result<Scan, String> {
    let lines = vision::recognize(png, languages)?;
    let text: Vec<_> = lines.iter().map(|line| line.text.as_str()).collect();
    Ok(Scan {
        page: index,
        language: vision::dominant_language(&text.join("\n")),
        lines,
        native,
    })
}

pub(super) use vision::supported_languages;

/// Split a line into words, keeping the space after each, with each word's
/// range in UTF-16 units (what Vision's ranges count in).
fn words(line: &str) -> Vec<(&str, usize, usize)> {
    let mut at = 0;
    line.split_inclusive(char::is_whitespace)
        .filter_map(|piece| {
            let start = at;
            at += piece.encode_utf16().count();
            let word = piece.trim_end();
            (!word.is_empty()).then(|| (piece, start, word.encode_utf16().count()))
        })
        .collect()
}

#[cfg(target_os = "macos")]
mod vision {
    use super::{Area, Line};
    use objc2::{
        class, msg_send,
        rc::{Allocated, Retained, autoreleasepool},
        runtime::AnyObject,
    };
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSError, NSRange, NSRect, NSString};

    #[link(name = "Vision", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "NaturalLanguage", kind = "framework")]
    unsafe extern "C" {}

    /// `VNRequestTextRecognitionLevelAccurate`.
    const ACCURATE: isize = 0;

    fn request() -> Retained<AnyObject> {
        // SAFETY: a plain allocation and a property set on the new request.
        unsafe {
            let request: Retained<AnyObject> = msg_send![class!(VNRecognizeTextRequest), new];
            let _: () = msg_send![&*request, setRecognitionLevel: ACCURATE];
            request
        }
    }

    pub(in super::super) fn supported_languages() -> Result<Vec<String>, String> {
        autoreleasepool(|_| {
            let request = request();
            // SAFETY: returns an autoreleased array of strings or nil.
            let languages: Option<Retained<NSArray<NSString>>> = unsafe {
                msg_send![
                    &*request,
                    supportedRecognitionLanguagesAndReturnError:
                        std::ptr::null_mut::<*mut NSError>()
                ]
            };
            languages
                .map(|all| all.iter().map(|tag| tag.to_string()).collect())
                .ok_or_else(|| "Vision cannot list its recognition languages".into())
        })
    }

    pub(super) fn dominant_language(text: &str) -> Option<String> {
        autoreleasepool(|_| {
            let text = NSString::from_str(text);
            // SAFETY: a class method returning an autoreleased string or nil.
            let tag: Option<Retained<NSString>> = unsafe {
                msg_send![class!(NLLanguageRecognizer), dominantLanguageForString: &*text]
            };
            tag.map(|tag| tag.to_string()).filter(|tag| tag != "und")
        })
    }

    fn area(rect: NSRect) -> Area {
        [
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        ]
    }

    /// Each word's own box, or the whole line when Vision cannot tell them
    /// apart.
    fn word_boxes(candidate: &AnyObject, text: &str, line: Area) -> Vec<(String, Area)> {
        let words = super::words(text);
        let boxes: Vec<Area> = words
            .iter()
            .filter_map(|&(_, location, length)| {
                // SAFETY: the range lies within the candidate's UTF-16
                // string; Vision returns an autoreleased observation or nil.
                unsafe {
                    let found: Option<Retained<AnyObject>> = msg_send![
                        candidate,
                        boundingBoxForRange: NSRange { location, length },
                        error: std::ptr::null_mut::<*mut NSError>()
                    ];
                    found.map(|found| area(msg_send![&*found, boundingBox]))
                }
            })
            .collect();
        let distinct =
            boxes.len() == words.len() && boxes.windows(2).all(|pair| pair[0] != pair[1]);
        if !distinct {
            return vec![(text.to_owned(), line)];
        }
        words
            .iter()
            .zip(boxes)
            .map(|(&(word, ..), found)| (word.to_owned(), found))
            .collect()
    }

    pub(super) fn recognize(png: &[u8], languages: &[String]) -> Result<Vec<Line>, String> {
        // SAFETY: VNImageRequestHandler and VNRecognizeTextRequest use their
        // synchronous Objective-C APIs. Objects stay on the worker and are
        // retained through performRequests. Only owned Rust values leave the
        // pool.
        autoreleasepool(|_| unsafe {
            let data = NSData::with_bytes(png);
            let options = NSDictionary::<NSString, AnyObject>::new();
            let allocated: Allocated<AnyObject> = msg_send![class!(VNImageRequestHandler), alloc];
            let handler: Retained<AnyObject> =
                msg_send![allocated, initWithData: &*data, options: &*options];
            let request = request();
            if languages.is_empty() {
                let _: () = msg_send![&*request, setAutomaticallyDetectsLanguage: true];
            } else {
                let tags: Vec<_> = languages.iter().map(|t| NSString::from_str(t)).collect();
                let tags: Vec<&NSString> = tags.iter().map(|t| &**t).collect();
                let tags = NSArray::from_slice(&tags);
                let _: () = msg_send![&*request, setRecognitionLanguages: &*tags];
            }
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
                    words: word_boxes(&candidate, &text, area(bounds)),
                    text,
                    confidence,
                });
            }
            Ok(lines)
        })
    }
}

#[cfg(not(target_os = "macos"))]
mod vision {
    use super::Line;

    const UNAVAILABLE: &str = "Local OCR requires macOS Vision";

    pub(in super::super) fn supported_languages() -> Result<Vec<String>, String> {
        Err(UNAVAILABLE.into())
    }

    pub(super) fn dominant_language(_: &str) -> Option<String> {
        None
    }

    pub(super) fn recognize(_: &[u8], _: &[String]) -> Result<Vec<Line>, String> {
        Err(UNAVAILABLE.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(lines: &[(&str, f32)]) -> Scan {
        Scan {
            page: 0,
            lines: lines
                .iter()
                .map(|&(text, confidence)| Line {
                    text: text.into(),
                    confidence,
                    words: vec![(text.into(), [0., 0., 0.5, 0.05])],
                })
                .collect(),
            language: Some("fr".into()),
            native: vec![[0., 0., 1., 0.1]],
        }
    }

    #[::core::prelude::v1::test]
    fn the_summary_counts_skipped_pages_and_languages() {
        let review = Review {
            pages: vec![0, 1],
            mode: OcrPageMode::ScannedOnly,
            scans: vec![scan(&[("un", 0.75), ("café", 0.95)])],
        };
        assert_eq!(
            review.summary(&[]),
            "1 page recognized · 1 with existing text skipped · 85% mean confidence · \
             Auto-Detect · Detected French"
        );
        assert_eq!(review.scans[0].text(), "un\ncafé");
        let two = Review {
            scans: vec![scan(&[("un", 0.75)]), scan(&[("deux", 0.95)])],
            ..review
        };
        assert!(two.summary(&[]).starts_with("2 pages recognized · "));
    }

    #[::core::prelude::v1::test]
    fn words_over_native_text_stay_out_of_the_layer_unless_forced() {
        let scan = scan(&[("Bates 001", 1.)]);
        assert!(scan.spans(OcrPageMode::ScannedOnly).is_empty());
        assert_eq!(scan.spans(OcrPageMode::ForceAll).len(), 1);
    }

    #[::core::prelude::v1::test]
    fn words_carry_utf16_ranges_and_their_spaces() {
        assert_eq!(
            words("né 𝄞  ok"),
            [("né ", 0, 2), ("𝄞 ", 3, 2), ("ok", 7, 2)]
        );
    }
}
