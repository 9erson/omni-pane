//! `Export Document as PDF…` (#602): the loaded body, or the active draft, as
//! an offline print document for the WebKit seam.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Context, PromptLevel, RenderImage, Window};
use image::RgbaImage;
use omni_core::document_draft::DocumentDraft;
use omni_core::document_text::Align;
use omni_core::web_pdf::{PageSetup, png_data_uri, printable_document};

use super::{
    Block, DocxDocument, DocxView, Heading, ListKind, Paragraph, Pictures, Run,
    doc_document_from_model, escape,
};

const CSS: &str = "p{margin:0 0 6pt;min-height:1em;white-space:pre-wrap}\
h1,h2,h3,h4,h5,h6,li,td{white-space:pre-wrap}\
img{display:block;margin:6pt auto}td{vertical-align:top}td p{margin:0}";

fn runs(out: &mut String, runs: &[Run]) {
    for run in runs {
        let mut value = escape(&run.text).replace('\n', "<br>");
        for (enabled, tag) in [
            (run.bold, "strong"),
            (run.italic, "em"),
            (run.underline, "u"),
            (run.strikethrough, "s"),
        ] {
            if enabled {
                value = format!("<{tag}>{value}</{tag}>");
            }
        }
        let mut style = String::new();
        if let Some(size) = run.size {
            let _ = write!(style, "font-size:{}pt;", f64::from(size) / 100.0);
        }
        if let Some([r, g, b]) = run.color {
            let _ = write!(style, "color:#{r:02x}{g:02x}{b:02x};");
        }
        if !style.is_empty() {
            value = format!("<span style=\"{style}\">{value}</span>");
        }
        if let Some(link) = &run.link {
            value = format!("<a href=\"{}\">{value}</a>", escape(link));
        }
        out.push_str(&value);
    }
}

fn element(out: &mut String, tag: &str, paragraph: &Paragraph) {
    let align = match paragraph.runs.first().and_then(|r| r.align) {
        Some(Align::Center) => " style=\"text-align:center\"",
        Some(Align::Right) => " style=\"text-align:right\"",
        Some(Align::Justify) => " style=\"text-align:justify\"",
        _ => "",
    };
    let _ = write!(out, "<{tag}{align}>");
    runs(out, &paragraph.runs);
    let _ = write!(out, "</{tag}>");
}

/// The body of `blocks`; `images` is indexed by the image blocks.
fn body(blocks: &[Block], images: &[RgbaImage]) -> Result<String, String> {
    let mut out = String::new();
    // Open lists, outermost first, each with its current item unclosed.
    let mut lists: Vec<&str> = Vec::new();
    let close = |out: &mut String, lists: &mut Vec<&str>, keep: usize| {
        while lists.len() > keep {
            let tag = lists.pop().unwrap_or("ul");
            let _ = write!(out, "</li></{tag}>");
        }
    };
    for block in blocks {
        if let Block::Paragraph(p) = block
            && p.heading.is_none()
            && let Some((kind, depth, number)) = p.list
        {
            let tag = if kind == ListKind::Ordered {
                "ol"
            } else {
                "ul"
            };
            let level = usize::from(depth) + 1;
            close(&mut out, &mut lists, level);
            if lists.len() == level && lists.last() != Some(&tag) {
                close(&mut out, &mut lists, level - 1);
            }
            if lists.len() == level {
                out.push_str("</li>");
            }
            while lists.len() < level {
                if kind == ListKind::Ordered && lists.len() + 1 == level {
                    let _ = write!(out, "<ol start=\"{}\">", number.max(1));
                } else {
                    let _ = write!(out, "<{tag}>");
                }
                lists.push(tag);
                if lists.len() < level {
                    out.push_str("<li>");
                }
            }
            element(&mut out, "li", p);
            // `element` closed the item; reopen so a nested list sits inside.
            out.truncate(out.len() - "</li>".len());
            continue;
        }
        close(&mut out, &mut lists, 0);
        match block {
            Block::Paragraph(p) => {
                let tag = match p.heading {
                    Some(Heading::Title) => "h1".to_owned(),
                    Some(Heading::H(n)) => format!("h{}", n.clamp(1, 6)),
                    None => "p".to_owned(),
                };
                element(&mut out, &tag, p);
            }
            Block::Table { rows, .. } => {
                out.push_str("<table><tbody>");
                for row in rows {
                    out.push_str("<tr>");
                    for cell in row {
                        let _ = write!(out, "<td colspan=\"{}\">", cell.colspan.max(1));
                        for paragraph in &cell.paragraphs {
                            element(&mut out, "p", paragraph);
                        }
                        out.push_str("</td>");
                    }
                    out.push_str("</tr>");
                }
                out.push_str("</tbody></table>");
            }
            Block::Image { image } => {
                if let Some(pixels) = images.get(*image) {
                    let _ = write!(out, "<img src=\"{}\" alt=\"\">", png_data_uri(pixels)?);
                }
            }
        }
    }
    close(&mut out, &mut lists, 0);
    Ok(out)
}

/// `blocks` without the runs the document hides, without the paragraphs that
/// held nothing else, and without the hidden pictures (counted in order).
fn shown(blocks: &[Block], vanished: &HashSet<usize>, pictures: &HashSet<usize>) -> Vec<Block> {
    let mut picture = 0;
    let paragraph = |p: &Paragraph| {
        let mut kept = p.clone();
        kept.runs
            .retain(|r| r.source.index().is_none_or(|i| !vanished.contains(&i)));
        (p.runs.is_empty() || !kept.runs.is_empty()).then_some(kept)
    };
    blocks
        .iter()
        .filter_map(|block| match block {
            Block::Paragraph(p) => paragraph(p).map(Block::Paragraph),
            Block::Table { rows, source } => Some(Block::Table {
                rows: rows
                    .iter()
                    .map(|row| {
                        row.iter()
                            .map(|cell| super::Cell {
                                paragraphs: cell.paragraphs.iter().filter_map(paragraph).collect(),
                                colspan: cell.colspan,
                            })
                            .collect()
                    })
                    .collect(),
                source: *source,
            }),
            Block::Image { image } => {
                picture += 1;
                (!pictures.contains(&(picture - 1))).then_some(Block::Image { image: *image })
            }
        })
        .collect()
}

/// The draft's blocks with the loaded pictures. Word and RTF drafts carry no
/// image blocks, so each goes back after as many text blocks as preceded it.
fn draft_blocks(doc: &DocxDocument, draft: &DocumentDraft, pictures: &Pictures) -> Vec<Block> {
    let mut blocks = doc_document_from_model(doc.format, draft.document(), pictures).blocks;
    if blocks.iter().any(|b| matches!(b, Block::Image { .. })) {
        return blocks;
    }
    let (mut text, mut inserted) = (0, 0);
    for block in &doc.blocks {
        match block {
            Block::Image { image } => {
                let at = (text + inserted).min(blocks.len());
                blocks.insert(at, Block::Image { image: *image });
                inserted += 1;
            }
            _ => text += 1,
        }
    }
    blocks
}

/// The view's decoded textures back as straight RGBA.
fn pixels(image: &RenderImage) -> Option<RgbaImage> {
    let size = image.size(0);
    let mut bytes = image.as_bytes(0)?.to_vec();
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, bytes)
}

impl DocxView {
    /// Confirm the fidelity notice, then write `wanted` (or `<stem>.pdf`,
    /// numbered past existing files).
    pub(crate) fn export_pdf(
        &mut self,
        wanted: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.doc.clone() else {
            self.status("Wait for the document to load before exporting.", cx);
            return;
        };
        if doc.truncated {
            self.status("Cannot export a truncated preview.", cx);
            return;
        }
        let draft = self.is_dirty(cx).then(|| {
            let editor = self.editor.read(cx);
            let mut draft = self.draft.clone();
            match draft.sync(editor.value().as_ref(), editor.cursor()) {
                Ok(()) => Ok(draft),
                // The styled model refused the edit: keep the words.
                Err(_) => Err(editor.value().to_string()),
            }
        });
        // Plain text cannot tell hidden words from the rest.
        if matches!(draft, Some(Err(_))) && !doc.vanished.is_empty() {
            self.status(
                "Save before exporting: this draft cannot leave out hidden text.",
                cx,
            );
            return;
        }
        let source = match &draft {
            None => "The loaded body is exported.",
            Some(Ok(_)) => "The current draft is exported.",
            Some(Err(_)) => "The current draft is exported as plain text, without formatting.",
        };
        let warning = format!(
            "{source} Page layout, headers, footers, footnotes, comments, hidden text and revision history are excluded. {} The original and draft stay unchanged.",
            doc.notice()
        );
        let wanted = wanted.unwrap_or_else(|| self.path.with_extension("pdf"));
        let answer = window.prompt(
            PromptLevel::Info,
            "Export document as PDF?",
            Some(&warning),
            &["Export PDF", "Cancel"],
            cx,
        );
        let textures: Vec<Arc<RenderImage>> = self.images.clone();
        let path = self.path.clone();
        cx.spawn(async move |weak, cx| {
            if !matches!(answer.await, Ok(0)) {
                return;
            }
            let title = crate::name(&path);
            let document_title = title.clone();
            let input = crate::web_pdf::Input::Document(Box::new(move || {
                let images: Vec<RgbaImage> = textures
                    .iter()
                    .map(|t| pixels(t).unwrap_or_default())
                    .collect();
                let html = match &draft {
                    Some(Err(text)) => text
                        .split("\n\n")
                        .map(|p| format!("<p>{}</p>", escape(p)))
                        .collect(),
                    Some(Ok(draft)) => body(
                        &shown(
                            &draft_blocks(&doc, draft, &doc.pictures),
                            &doc.vanished,
                            &doc.vanished_pictures,
                        ),
                        &images,
                    )?,
                    None => body(
                        &shown(&doc.blocks, &doc.vanished, &doc.vanished_pictures),
                        &images,
                    )?,
                };
                Ok(crate::web_pdf::Document {
                    html: printable_document(&document_title, &html, CSS).into_bytes(),
                    utf8: true,
                    root: None,
                    setup: None,
                })
            }));
            let Ok(outcome) = cx.update(|cx| {
                let (job, served) = crate::web_pdf::job(
                    format!("Export {title} as PDF"),
                    path.clone(),
                    wanted,
                    PageSetup::default(),
                    input,
                    None,
                    cx.background_executor().clone(),
                );
                cx.spawn(async move |_| served.await).detach();
                crate::jobs::JobManager::global(cx)
                    .update(cx, |jobs, cx| jobs.submit_observed(job, cx).1)
            }) else {
                return;
            };
            let Ok(outcome) = outcome.await else {
                return;
            };
            let message = match outcome.state {
                omni_core::jobs::JobState::Succeeded => {
                    outcome.message.unwrap_or_else(|| "Exported PDF".into())
                }
                omni_core::jobs::JobState::Cancelled => "Export cancelled".into(),
                _ => format!("Export failed: {}", outcome.first_error.unwrap_or_default()),
            };
            let _ = weak.update(cx, |this, cx| this.status(message, cx));
        })
        .detach();
    }
}

/// The print page of the file at `path`, for the WebKit render test.
#[cfg(test)]
pub(crate) fn print_document(path: &std::path::Path) -> Result<String, String> {
    let (doc, _) = super::load_doc(path)?;
    Ok(printable_document(
        "doc",
        &body(
            &shown(&doc.blocks, &doc.vanished, &doc.vanished_pictures),
            &doc.images,
        )?,
        CSS,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_word_text_never_prints() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memo.docx");
        let ns = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
        let run = |props: &str, text: &str| {
            format!("<w:r><w:rPr>{props}</w:rPr><w:t xml:space=\"preserve\">{text}</w:t></w:r>")
        };
        let document = format!(
            "<w:document {ns}><w:body><w:p>{}{}{}{}</w:p><w:p><w:pPr><w:pStyle w:val=\"Secret\"/></w:pPr>{}{}</w:p></w:body></w:document>",
            run("", "shown "),
            run("<w:vanish/>", "directsecret"),
            run("<w:rStyle w:val=\"Child\"/>", "stylesecret"),
            run("<w:vanish w:val=\"0\"/>", "alsoshown"),
            run("", "paragraphsecret"),
            run("<w:vanish w:val=\"false\"/>", "overridden"),
        );
        let styles = format!(
            "<w:styles {ns}><w:style w:styleId=\"Secret\"><w:rPr><w:vanish/></w:rPr></w:style><w:style w:styleId=\"Child\"><w:basedOn w:val=\"Secret\"/></w:style></w:styles>"
        );
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, data) in [("word/document.xml", document), ("word/styles.xml", styles)] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zip, data.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let html = print_document(&path).unwrap();
        for shown in ["shown ", "alsoshown", "overridden"] {
            assert!(html.contains(shown), "{html}");
        }
        assert!(!html.contains("secret"), "{html}");
    }

    #[test]
    fn hidden_odt_text_and_pictures_never_print() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memo.odt");
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:xlink="http://www.w3.org/1999/xlink"><office:automatic-styles><style:style style:name="T1" style:family="text"><style:text-properties text:display="none"/></style:style></office:automatic-styles><office:body><office:text><text:p>shown <text:span text:style-name="T1">spansecret</text:span></text:p><text:p><text:hidden-paragraph text:is-hidden="true"/>paragraphsecret<draw:frame><draw:image xlink:href="Pictures/a.png"/></draw:frame></text:p><text:p><draw:frame><draw:image xlink:href="Pictures/a.png"/></draw:frame>after</text:p></office:text></office:body></office:document-content>"#;
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(RgbaImage::new(2, 2))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, data) in [
            ("mimetype", omni_core::odt::ODT_MIMETYPE.as_bytes()),
            ("content.xml", content.as_bytes()),
            ("Pictures/a.png", png.get_ref()),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut zip, data).unwrap();
        }
        zip.finish().unwrap();
        let html = print_document(&path).unwrap();
        assert!(html.contains("shown ") && html.contains("after"), "{html}");
        assert!(!html.contains("secret"), "{html}");
        assert_eq!(html.matches("<img ").count(), 1, "{html}");
    }

    #[test]
    fn a_draft_keeps_the_loaded_pictures_in_place() {
        use omni_core::document_text as shared;
        let paragraph = |text: &str| {
            shared::Block::Paragraph(shared::Paragraph {
                runs: vec![shared::Run::plain(text)],
                ..Default::default()
            })
        };
        let model = shared::Document {
            blocks: vec![paragraph("one"), paragraph("two")],
        };
        let mut doc =
            doc_document_from_model(super::super::DocFormat::Docx, &model, &Pictures::new());
        doc.blocks.insert(1, Block::Image { image: 0 });
        let draft = DocumentDraft::new(shared::Document {
            blocks: vec![paragraph("one edited"), paragraph("two")],
        });
        let pixels = [RgbaImage::new(1, 1)];
        let html = body(&draft_blocks(&doc, &draft, &Pictures::new()), &pixels).unwrap();
        assert!(html.starts_with("<p>one edited</p><img src=\"data:image/png;base64,"));
        assert!(html.ends_with("<p>two</p>"));
    }

    #[test]
    fn lists_nest_and_text_is_escaped() {
        let item = |text: &str, depth, number| {
            Block::Paragraph(Paragraph {
                runs: vec![Run {
                    text: text.into(),
                    bold: true,
                    ..Run::default()
                }],
                list: Some((ListKind::Ordered, depth, number)),
                ..Paragraph::default()
            })
        };
        let html = body(&[item("a<", 0, 1), item("b", 1, 1), item("c", 0, 2)], &[]).unwrap();
        assert_eq!(
            html,
            "<ol start=\"1\"><li><strong>a&lt;</strong><ol start=\"1\"><li><strong>b</strong></li></ol></li><li><strong>c</strong></li></ol>"
        );
    }
}
