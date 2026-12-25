//! Searchable-PDF text layer (#584): recognized text drawn invisibly (`3 Tr`)
//! over a scan in an embedded Unicode `Type0` font. Boxes are given as the
//! reader sees the page, so `/Rotate` and `/CropBox` are handled once, by
//! [`PageFrame`](crate::pdf_stamp::PageFrame).

use lopdf::Document;

use crate::pdf_stamp::{FontChoice, PageFrame, font::Fonts, write};

/// Which of the selected pages are recognized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OcrPageMode {
    #[default]
    ScannedOnly,
    MixedAndScanned,
    ForceAll,
}

/// What a page already holds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageFacts {
    /// Non-whitespace characters in the text layer.
    pub native_chars: usize,
    /// Share of the page covered by images, `0.0..=1.0`.
    pub image_coverage: f64,
}

/// Most characters a header, footer, watermark or Bates stamp adds to a scan.
const TRIVIAL_CHARS: usize = 200;
/// An image this large on a scan means the page itself is a picture.
const SCAN_COVERAGE: f64 = 0.5;
/// An image this large may hold text worth recognizing.
const MIXED_COVERAGE: f64 = 0.1;

impl OcrPageMode {
    pub const ALL: [Self; 3] = [Self::ScannedOnly, Self::MixedAndScanned, Self::ForceAll];

    pub fn label(self) -> &'static str {
        match self {
            Self::ScannedOnly => "Scanned pages only",
            Self::MixedAndScanned => "Mixed text + image pages",
            Self::ForceAll => "Re-OCR all pages",
        }
    }

    pub fn recognizes(self, facts: PageFacts) -> bool {
        let scan = facts.native_chars == 0
            || (facts.native_chars <= TRIVIAL_CHARS && facts.image_coverage >= SCAN_COVERAGE);
        match self {
            Self::ScannedOnly => scan,
            Self::MixedAndScanned => scan || facts.image_coverage >= MIXED_COVERAGE,
            Self::ForceAll => true,
        }
    }
}

/// Refuse a chosen language this Mac's Vision cannot recognize. An empty
/// choice means automatic detection.
pub fn validate_languages(chosen: &[String], supported: &[String]) -> Result<(), String> {
    match chosen.iter().find(|tag| !supported.contains(tag)) {
        Some(tag) => Err(format!(
            "This Mac's Vision has no {} recognition ({tag})",
            language_name(tag)
        )),
        None => Ok(()),
    }
}

/// A readable name for a BCP-47 tag, or the tag itself.
pub fn language_name(tag: &str) -> String {
    let base = tag.split('-').next().unwrap_or(tag);
    let name = match base {
        "ar" | "ars" => "Arabic",
        "cs" => "Czech",
        "da" => "Danish",
        "de" => "German",
        "el" => "Greek",
        "en" => "English",
        "es" => "Spanish",
        "fr" => "French",
        "id" => "Indonesian",
        "it" => "Italian",
        "ja" => "Japanese",
        "ko" => "Korean",
        "ms" => "Malay",
        "nb" | "nn" | "no" => "Norwegian",
        "nl" => "Dutch",
        "pl" => "Polish",
        "pt" => "Portuguese",
        "ro" => "Romanian",
        "ru" => "Russian",
        "sv" => "Swedish",
        "th" => "Thai",
        "tr" => "Turkish",
        "uk" => "Ukrainian",
        "vi" => "Vietnamese",
        "yue" => "Cantonese",
        "zh" => "Chinese",
        _ => return tag.to_owned(),
    };
    match tag.split_once('-') {
        Some((_, "Hans")) => format!("{name} (Simplified)"),
        Some((_, "Hant")) => format!("{name} (Traditional)"),
        _ => name.to_owned(),
    }
}

/// A `[left, bottom, right, top]` user-space box as `[x, y, width, height]`
/// fractions of the displayed page: the inverse of [`PageFrame::matrix`].
pub fn displayed(frame: PageFrame, [l, b, r, t]: [f64; 4]) -> [f64; 4] {
    let [ma, mb, mc, md, me, mf] = frame.matrix();
    let (width, height) = frame.visual_size();
    // The matrix is a quarter turn, so its inverse is its transpose.
    let visual = |x: f64, y: f64| {
        let (x, y) = (x - me, y - mf);
        ((ma * x + mb * y) / width, (mc * x + md * y) / height)
    };
    let (a, c) = (visual(l, b), visual(r, t));
    [
        a.0.min(c.0),
        a.1.min(c.1),
        (a.0 - c.0).abs(),
        (a.1 - c.1).abs(),
    ]
}

/// Whether a recognized box sits on existing text: its centre falls in one of
/// the `[x, y, width, height]` boxes. Such words are already searchable.
pub fn over_native(span: &Span, native: &[[f64; 4]]) -> bool {
    let (cx, cy) = (span.x + span.width / 2., span.y + span.height / 2.);
    native
        .iter()
        .any(|&[x, y, w, h]| cx >= x && cx <= x + w && cy >= y && cy <= y + h)
}

/// Recognized `(zero-based page, lines)` as text, pages split by form feeds.
pub fn plain_text(pages: &[(u32, Vec<&str>)]) -> String {
    pages
        .iter()
        .map(|(_, lines)| lines.join("\n"))
        .collect::<Vec<_>>()
        .join("\n\x0c\n")
}

/// The same as Markdown. Scan content is indented code, so it stays inert.
pub fn markdown(pages: &[(u32, Vec<&str>)]) -> String {
    let mut out = String::new();
    for (page, lines) in pages {
        out.push_str(&format!("## Page {}\n\n", page + 1));
        for line in lines {
            out.push_str("    ");
            out.push_str(&line.replace(['\r', '\n'], " "));
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

/// Recognized text and where it sits: fractions of the page as displayed,
/// origin bottom-left (Vision's convention).
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// `bytes` with an invisible text layer on each `(zero-based page, spans)`.
/// A span's trailing space is kept in the text but not fitted into its box.
/// `check` runs before each page and stops the rewrite by failing.
pub fn add_text_layer(
    bytes: &[u8],
    pages: &[(usize, Vec<Span>)],
    check: &dyn Fn() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let mut doc = Document::load_mem(bytes).map_err(|_| "Cannot safely rewrite this PDF")?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err("Protected PDF · it can't be changed".into());
    }
    let ids: Vec<_> = doc.get_pages().into_values().collect();
    let mut fonts = Fonts::default();
    let mut drawn = Vec::new();
    for (index, spans) in pages {
        check()?;
        let &page = ids.get(*index).ok_or("No such page")?;
        let (width, height) = write::frame(&doc, page).visual_size();
        let mut ops = String::from("3 Tr\n");
        for span in spans {
            let (w, h) = (span.width * width, span.height * height);
            if span.text.trim().is_empty() || w <= 0. || h <= 0. {
                continue;
            }
            let run = fonts.shape(&mut doc, FontChoice::default(), &span.text)?;
            // Size the run to the box height, then stretch it to the width.
            let size = h / run.height(1.);
            let word = span.text.trim_end();
            let advance = if word.len() == span.text.len() {
                run.width(size)
            } else {
                fonts
                    .shape(&mut doc, FontChoice::default(), word)?
                    .width(size)
            };
            if advance <= 0. {
                continue;
            }
            ops.push_str(&format!(
                "q {:.5} 0 0 1 {:.3} {:.3} cm\n{}Q\n",
                w / advance,
                span.x * width,
                span.y * height,
                run.draw_joined(&fonts, size),
            ));
        }
        drawn.push((page, ops));
    }
    let resources = [("Font", fonts.resources())];
    for (page, ops) in drawn {
        write::attach(&mut doc, page, &ops, false, &resources)?;
    }
    fonts.embed(&mut doc)?;
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|_| "Cannot write the searchable PDF")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Object, dictionary};

    /// A blank page, 700×900, cropped to 400×600 at (50, 60).
    fn page(turn: i64) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let tree = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => tree,
            "MediaBox" => vec![0.into(), 0.into(), 700.into(), 900.into()],
            "CropBox" => vec![50.into(), 60.into(), 450.into(), 660.into()],
            "Rotate" => turn,
        });
        doc.objects.insert(
            tree,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
            ),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        doc.trailer.set("Root", catalog);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    /// Where the layer's origin and its x axis's direction land in user space.
    fn placement(bytes: &[u8]) -> ((f64, f64), (f64, f64)) {
        let doc = Document::load_mem(bytes).unwrap();
        let id = doc.get_pages()[&1];
        let content = lopdf::content::Content::decode(&doc.get_page_content(id)).unwrap();
        let matrices: Vec<Vec<f64>> = content
            .operations
            .iter()
            .filter(|op| op.operator == "cm")
            .map(|op| {
                op.operands
                    .iter()
                    .map(|v| f64::from(v.as_float().unwrap()))
                    .collect()
            })
            .collect();
        let [frame, line] = &matrices[..] else {
            panic!("{matrices:?}")
        };
        let origin = (
            frame[0] * line[4] + frame[2] * line[5] + frame[4],
            frame[1] * line[4] + frame[3] * line[5] + frame[5],
        );
        (origin, (frame[0], frame[1]))
    }

    #[test]
    fn a_box_on_the_displayed_page_maps_through_rotate_and_cropbox() {
        // Box origin at 10% across and 80% up the page as displayed.
        let span = Span {
            text: "x".into(),
            x: 0.1,
            y: 0.8,
            width: 0.5,
            height: 0.05,
        };
        // Worked by hand: origin in user space, and which way text runs.
        for (turn, origin, along) in [
            (0, (90., 540.), (1., 0.)),
            (90, (130., 120.), (0., 1.)),
            (180, (410., 180.), (-1., 0.)),
            (270, (370., 600.), (0., -1.)),
        ] {
            let bytes =
                add_text_layer(&page(turn), &[(0, vec![span.clone()])], &|| Ok(())).unwrap();
            assert_eq!(placement(&bytes), (origin, along), "turn {turn}");
        }
    }

    #[test]
    fn a_second_layer_keeps_the_first_ones_font() {
        let span = |text: &str| Span {
            text: text.into(),
            x: 0.1,
            y: 0.5,
            width: 0.5,
            height: 0.05,
        };
        let once = add_text_layer(&page(0), &[(0, vec![span("one")])], &|| Ok(())).unwrap();
        let twice = add_text_layer(&once, &[(0, vec![span("two")])], &|| Ok(())).unwrap();
        let doc = Document::load_mem(&twice).unwrap();
        let fonts = doc.get_page_fonts(doc.get_pages()[&1]).unwrap();
        assert_eq!(fonts.len(), 2, "{:?}", fonts.keys());
    }

    #[test]
    fn page_modes_tell_scans_from_native_pages() {
        let facts = |native_chars, image_coverage| PageFacts {
            native_chars,
            image_coverage,
        };
        let (blank_scan, stamped_scan, digital, letterhead) = (
            facts(0, 1.),
            facts(24, 0.95),
            facts(1800, 0.),
            facts(900, 0.2),
        );
        // A short digital page is not a scan just because it says little.
        let title_page = facts(40, 0.);
        for (mode, want) in [
            (OcrPageMode::ScannedOnly, [true, true, false, false, false]),
            (
                OcrPageMode::MixedAndScanned,
                [true, true, false, true, false],
            ),
            (OcrPageMode::ForceAll, [true; 5]),
        ] {
            let got = [blank_scan, stamped_scan, digital, letterhead, title_page]
                .map(|page| mode.recognizes(page));
            assert_eq!(got, want, "{mode:?}");
        }
    }

    #[test]
    fn a_missing_language_is_named() {
        let supported = vec!["en-US".to_owned(), "fr-FR".to_owned()];
        assert_eq!(validate_languages(&[], &supported), Ok(()));
        assert_eq!(validate_languages(&supported, &supported), Ok(()));
        assert_eq!(
            validate_languages(&["ko-KR".to_owned()], &supported),
            Err("This Mac's Vision has no Korean recognition (ko-KR)".to_owned())
        );
    }

    #[test]
    fn user_boxes_return_to_the_displayed_page() {
        // The box the turn test draws at, back from user space.
        for (quarters, user) in [(0, [90., 540., 290., 570.]), (1, [110., 120., 130., 420.])] {
            let frame = PageFrame {
                bounds: [50., 60., 450., 660.],
                quarters,
            };
            let got = displayed(frame, user);
            let want = [0.1, 0.8, 0.5, 0.05];
            for (got, want) in got.iter().zip(want) {
                assert!((got - want).abs() < 1e-9, "{quarters}: {got} {want}");
            }
        }
    }

    #[test]
    fn exports_split_pages_and_keep_markdown_inert() {
        let pages = [(0, vec!["a", "b"]), (4, vec!["<img src=x>"])];
        assert_eq!(plain_text(&pages), "a\nb\n\x0c\n<img src=x>");
        assert_eq!(
            markdown(&pages),
            "## Page 1\n\n    a\n    b\n\n## Page 5\n\n    <img src=x>\n\n"
        );
    }
}
