//! The pure half of the WebKit print-to-PDF seam (#595): page setup, the
//! offline content policy, the print templates and the framing of a single
//! long page. `omni-pane::web_pdf` renders the HTML these produce.

use crate::convert::{
    OptionField, OptionKind, OptionSchema, OptionValue, OptionValues, VisibilityCondition,
};
use lopdf::{Dictionary, Document, Object, Stream};

pub const UNAVAILABLE: &str = "Export as PDF needs macOS WebKit (unavailable on this platform)";

/// Local documents may style themselves and show local pictures and fonts.
/// Nothing may reach the network or run.
pub const OFFLINE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline' omni-export:; \
img-src data: omni-export:; font-src data: omni-export:; form-action 'none'";

/// The URL scheme local documents and their assets load through.
pub const SCHEME: &str = "omni-export";

/// The tallest page PDF readers are required to accept, in points.
pub const MAX_PAGE_HEIGHT: f64 = 14_400.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaperSize {
    #[default]
    Letter,
    A4,
    A3,
    A5,
}

impl PaperSize {
    /// Portrait width and height in points.
    pub fn points(self) -> (f64, f64) {
        match self {
            Self::Letter => (612.0, 792.0),
            Self::A4 => (595.28, 841.89),
            Self::A3 => (841.89, 1190.55),
            Self::A5 => (419.53, 595.28),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageMode {
    #[default]
    Paginated,
    SingleLong,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSetup {
    pub paper: PaperSize,
    pub landscape: bool,
    /// The same margin on all four sides, in points.
    pub margin: f64,
    pub mode: PageMode,
    /// Layout width in CSS pixels; `None` lays out at the printable width.
    pub viewport: Option<u32>,
}

impl Default for PageSetup {
    fn default() -> Self {
        Self {
            paper: PaperSize::Letter,
            landscape: false,
            margin: 36.0,
            mode: PageMode::Paginated,
            viewport: None,
        }
    }
}

impl PageSetup {
    /// Width and height of one sheet in points.
    pub fn page_size(&self) -> (f64, f64) {
        let (w, h) = self.paper.points();
        if self.landscape { (h, w) } else { (w, h) }
    }

    /// The width left between the margins.
    pub fn printable_width(&self) -> f64 {
        self.page_size().0 - 2.0 * self.margin
    }

    /// Read the sheet's values; missing or unknown ones keep the default.
    pub fn from_values(values: &OptionValues) -> Self {
        let text = |key| match values.get(key) {
            Some(OptionValue::Choice(v)) => v.as_str(),
            _ => "",
        };
        let default = Self::default();
        Self {
            paper: match text("paper") {
                "a4" => PaperSize::A4,
                "a3" => PaperSize::A3,
                "a5" => PaperSize::A5,
                _ => default.paper,
            },
            landscape: text("orientation") == "landscape",
            margin: match text("margins") {
                "none" => 0.0,
                "small" => 18.0,
                "large" => 72.0,
                _ => default.margin,
            },
            mode: match text("pages") {
                "single" => PageMode::SingleLong,
                _ => default.mode,
            },
            viewport: text("viewport").parse().ok(),
        }
    }
}

pub(crate) fn choice(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    choices: &'static [(&'static str, &'static str)],
    default: &'static str,
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind: OptionKind::EnumChoice { choices, default },
        visible_when: VisibilityCondition::Always,
        required: false,
    }
}

/// The export form. `viewport` adds the width presets for HTML.
pub fn option_schema(viewport: bool) -> OptionSchema {
    let mut fields = vec![
        choice(
            "paper",
            "Paper Size",
            "Sheet size.",
            &[
                ("letter", "US Letter"),
                ("a4", "A4"),
                ("a3", "A3"),
                ("a5", "A5"),
            ],
            "letter",
        ),
        choice(
            "orientation",
            "Orientation",
            "Sheet direction.",
            &[("portrait", "Portrait"), ("landscape", "Landscape")],
            "portrait",
        ),
        choice(
            "margins",
            "Margins",
            "Blank border on every side.",
            &[
                ("none", "None"),
                ("small", "Small"),
                ("medium", "Medium"),
                ("large", "Large"),
            ],
            "medium",
        ),
        choice(
            "pages",
            "Pages",
            "Split into sheets, or keep everything on one tall page.",
            &[("paginated", "Paginated"), ("single", "Single Long Page")],
            "paginated",
        ),
    ];
    if viewport {
        fields.push(choice(
            "viewport",
            "Viewport Width",
            "The window width the page is laid out for.",
            &[
                ("page", "Page Width"),
                ("1440", "Desktop 1440"),
                ("1920", "Desktop 1920"),
                ("768", "Tablet 768"),
                ("320", "Mobile 320"),
            ],
            "page",
        ));
    }
    OptionSchema::new(fields)
}

/// Escape text for HTML: the four markup-significant characters.
pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

const BASE_CSS: &str = "html{background:#fff;color:#111}\
body{margin:0;font:11pt/1.5 -apple-system,'Helvetica Neue',sans-serif;overflow-wrap:anywhere}\
h1,h2,h3,h4,h5,h6{line-height:1.25;break-after:avoid}\
pre,code{font:9.5pt/1.45 ui-monospace,Menlo,monospace}\
pre{white-space:pre-wrap;background:#f5f5f5;padding:8pt;border-radius:4pt}\
table{border-collapse:collapse;max-width:100%}\
thead{display:table-header-group}tr{break-inside:avoid}\
th,td{border:1px solid #bbb;padding:3pt 6pt;text-align:left}\
blockquote{margin-left:0;padding-left:10pt;border-left:3px solid #ccc;color:#555}\
img{max-width:100%}";

/// `pixels` as an inline PNG address for a print document.
pub fn png_data_uri(pixels: &image::RgbaImage) -> Result<String, String> {
    use base64::Engine as _;
    let png = crate::media_transforms::encode_png(pixels.clone())?;
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    ))
}

/// A self-contained offline document around trusted-markup `body`: the one
/// template every generated export (Markdown, text, and later documents and
/// spreadsheets) goes through.
pub fn printable_document(title: &str, body: &str, css: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{OFFLINE_CSP}\">\
<title>{}</title><style>{BASE_CSS}{css}</style></head><body>{body}</body></html>",
        escape_html(title)
    )
}

/// Markdown as a print document. Raw HTML in the source shows as text.
pub fn markdown_document(title: &str, text: &str) -> String {
    let (skip, _) = crate::markdown::scan_front_matter(text);
    printable_document(title, &crate::export::markdown_body(&text[skip..]), "")
}

/// Source or plain text in wrapped monospace, keeping every character.
pub fn source_document(title: &str, text: &str) -> String {
    // A parser drops one newline straight after <pre>; give it that one.
    let body = format!("<pre>\n{}</pre>", escape_html(text));
    printable_document(
        title,
        &body,
        "pre{background:none;padding:0;margin:0;tab-size:4}",
    )
}

/// Put WebKit's one tall page on a page as wide as the chosen paper, inside
/// the chosen margins. Content and links scale together.
pub fn frame_long_page(pdf: &[u8], setup: &PageSetup) -> Result<Vec<u8>, String> {
    let broken = |e: lopdf::Error| format!("Could not lay out the page: {e}");
    let mut doc = Document::load_mem(pdf).map_err(broken)?;
    let page_id = *doc
        .get_pages()
        .values()
        .next()
        .ok_or("WebKit produced no page")?;
    let media = {
        let page = doc.get_dictionary(page_id).map_err(broken)?;
        let mut owner: &Dictionary = page;
        loop {
            if let Ok(found) = owner.get(b"MediaBox") {
                let found = doc.dereference(found).map_err(broken)?.1;
                break found
                    .as_array()
                    .map_err(broken)?
                    .iter()
                    .map(|n| n.as_float().map(f64::from))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(broken)?;
            }
            let parent = owner
                .get(b"Parent")
                .and_then(Object::as_reference)
                .map_err(broken)?;
            owner = doc.get_dictionary(parent).map_err(broken)?;
        }
    };
    let [x0, y0, x1, y1] = media[..] else {
        return Err("WebKit produced a page without a size".into());
    };
    let (width, height) = (x1 - x0, y1 - y0);
    if width <= 0.0 || height <= 0.0 {
        return Err("WebKit produced an empty page".into());
    }
    let page_width = setup.page_size().0;
    let scale = setup.printable_width() / width;
    let page_height = height * scale + 2.0 * setup.margin;
    if page_height > MAX_PAGE_HEIGHT {
        return Err("Too tall for a single page; choose Paginated".into());
    }
    let (tx, ty) = (setup.margin - x0 * scale, setup.margin - y0 * scale);

    let annots: Vec<Object> = doc
        .get_dictionary(page_id)
        .and_then(|page| page.get(b"Annots"))
        .and_then(|a| doc.dereference(a))
        .and_then(|(_, a)| a.as_array().cloned())
        .unwrap_or_default();
    for annot in annots {
        let Ok(id) = annot.as_reference() else {
            continue;
        };
        let Ok(rect) = doc
            .get_dictionary(id)
            .and_then(|a| a.get(b"Rect"))
            .and_then(Object::as_array)
            .cloned()
        else {
            continue;
        };
        let moved: Vec<Object> = rect
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                let shift = if i % 2 == 0 { tx } else { ty };
                let value = f64::from(n.as_float().ok()?) * scale + shift;
                Some(Object::Real(value))
            })
            .collect();
        if let Ok(dict) = doc.get_dictionary_mut(id) {
            dict.set("Rect", moved);
        }
    }

    let open = doc.add_object(Stream::new(
        Dictionary::new(),
        format!("q {scale:.6} 0 0 {scale:.6} {tx:.4} {ty:.4} cm\n").into_bytes(),
    ));
    let close = doc.add_object(Stream::new(Dictionary::new(), b"\nQ\n".to_vec()));
    let mut contents = vec![Object::Reference(open)];
    contents.extend(
        doc.get_page_contents(page_id)
            .into_iter()
            .map(Object::Reference),
    );
    contents.push(Object::Reference(close));
    let page = doc.get_dictionary_mut(page_id).map_err(broken)?;
    page.set("Contents", contents);
    let media: Vec<Object> = [0.0, 0.0, page_width, page_height]
        .into_iter()
        .map(|n| Object::Real(n))
        .collect();
    page.set("MediaBox", media.clone());
    page.set("CropBox", media);
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| format!("Could not write the page: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    fn values(pairs: &[(&str, &str)]) -> OptionValues {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), OptionValue::Choice(v.to_string())))
            .collect()
    }

    #[test]
    fn page_setup_follows_the_form() {
        let setup = PageSetup::from_values(&values(&[
            ("paper", "a4"),
            ("orientation", "landscape"),
            ("margins", "none"),
            ("pages", "single"),
            ("viewport", "768"),
        ]));
        assert_eq!(setup.page_size(), (841.89, 595.28));
        assert_eq!(setup.printable_width(), 841.89);
        assert_eq!(setup.mode, PageMode::SingleLong);
        assert_eq!(setup.viewport, Some(768));
        let default = PageSetup::from_values(&values(&[("viewport", "page")]));
        assert_eq!(default, PageSetup::default());
    }

    #[test]
    fn generated_documents_are_offline_and_escaped() {
        let markdown = markdown_document(
            "a<b",
            "---\ntitle: x\n---\n# Head\n\n<script>bad()</script>\n\n- [x] done\n\n| a |\n|---|\n| 1 |\n",
        );
        assert!(markdown.contains(OFFLINE_CSP));
        assert!(markdown.contains("<title>a&lt;b</title>"));
        assert!(markdown.contains("<h1>Head</h1>"));
        assert!(markdown.contains("<table>"));
        assert!(markdown.contains("type=\"checkbox\""));
        assert!(!markdown.contains("<script>"));
        assert!(!markdown.contains("title: x"));
        let source = source_document("s", "\n<a href=\"x\">&");
        assert!(source.contains("<pre>\n\n&lt;a href=&quot;x&quot;&gt;&amp;</pre>"));
    }

    fn one_page(width: i64, height: i64) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        let content = doc.add_object(Stream::new(Dictionary::new(), b"0 0 m".to_vec()));
        let link = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link",
            "Rect" => vec![0.into(), 0.into(), 100.into(), 50.into()],
        });
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "Annots" => vec![Object::Reference(link)],
        });
        doc.objects.insert(
            pages,
            dictionary! {
                "Type" => "Pages", "Count" => 1, "Kids" => vec![Object::Reference(page)],
                "MediaBox" => vec![0.into(), 0.into(), width.into(), height.into()],
            }
            .into(),
        );
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", root);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn a_long_page_takes_the_paper_width_and_margins() {
        let setup = PageSetup {
            margin: 56.0,
            ..PageSetup::default()
        };
        // 1000 wide scales by 0.5 into the 500 points between the margins.
        let framed = frame_long_page(&one_page(1000, 4000), &setup).unwrap();
        let doc = Document::load_mem(&framed).unwrap();
        let page = *doc.get_pages().values().next().unwrap();
        let box_of = |dict: &Dictionary, key: &[u8]| -> Vec<f32> {
            dict.get(key)
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_float().unwrap())
                .collect()
        };
        let dict = doc.get_dictionary(page).unwrap();
        assert_eq!(box_of(dict, b"MediaBox"), [0.0, 0.0, 612.0, 2112.0]);
        let link = dict.get(b"Annots").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap();
        assert_eq!(
            box_of(doc.get_dictionary(link).unwrap(), b"Rect"),
            [56.0, 56.0, 106.0, 81.0]
        );
        let content = String::from_utf8(doc.get_page_content(page)).unwrap();
        assert!(content.starts_with("q 0.500000"), "{content}");
    }

    #[test]
    fn an_over_tall_long_page_is_refused() {
        let error = frame_long_page(&one_page(100, 10_000), &PageSetup::default()).unwrap_err();
        assert!(error.contains("Paginated"), "{error}");
    }
}
