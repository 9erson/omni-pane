//! A `.docx` package from the layout structure (#608).

use std::io::{Cursor, Write};

use zip::write::SimpleFileOptions;

use super::{Block, Document, Run};

/// An image of the document as PNG, with its size on the page in points.
pub struct Picture {
    pub png: Vec<u8>,
    pub width: f32,
    pub height: f32,
}

fn escape(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            matches!(c, '\t' | '\n') || (c >= ' ' && !matches!(c, '\u{fffe}' | '\u{ffff}'))
        })
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn run_xml(run: &Run) -> String {
    let mut props = String::new();
    if run.mono {
        props.push_str("<w:rFonts w:ascii=\"Courier New\" w:hAnsi=\"Courier New\"/>");
    }
    if run.bold {
        props.push_str("<w:b/>");
    }
    if run.italic {
        props.push_str("<w:i/>");
    }
    if run.link.is_some() {
        props.push_str("<w:color w:val=\"0563C1\"/><w:u w:val=\"single\"/>");
    }
    format!(
        "<w:r><w:rPr>{props}</w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
        escape(&run.text)
    )
}

#[derive(Default)]
struct Parts {
    body: String,
    relations: String,
    next: usize,
    media: Vec<(String, Vec<u8>)>,
    /// One numbering instance per ordered list, with its first number.
    lists: Vec<u32>,
}

impl Parts {
    fn relate(&mut self, kind: &str, target: &str, external: bool) -> String {
        self.next += 1;
        let id = format!("rId{}", self.next + 10);
        let mode = if external {
            " TargetMode=\"External\""
        } else {
            ""
        };
        self.relations.push_str(&format!(
            "<Relationship Id=\"{id}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/{kind}\" Target=\"{}\"{mode}/>",
            escape(target)
        ));
        id
    }

    fn inline(&mut self, runs: &[Run]) -> String {
        let mut out = String::new();
        let mut i = 0;
        while i < runs.len() {
            let link = &runs[i].link;
            let end = runs[i..]
                .iter()
                .position(|r| &r.link != link)
                .map_or(runs.len(), |n| i + n);
            let inner: String = runs[i..end].iter().map(run_xml).collect();
            match link {
                Some(uri) => {
                    let id = self.relate("hyperlink", uri, true);
                    out.push_str(&format!("<w:hyperlink r:id=\"{id}\">{inner}</w:hyperlink>"));
                }
                None => out.push_str(&inner),
            }
            i = end;
        }
        out
    }

    fn paragraph(&mut self, props: &str, runs: &[Run]) {
        let inner = self.inline(runs);
        self.body
            .push_str(&format!("<w:p><w:pPr>{props}</w:pPr>{inner}</w:p>"));
    }

    fn table(&mut self, rows: &[Vec<String>]) {
        let columns = rows.first().map_or(0, Vec::len).max(1);
        let width = 9360 / columns;
        self.body
            .push_str("<w:tbl><w:tblPr><w:tblW w:w=\"0\" w:type=\"auto\"/><w:tblBorders>");
        for side in ["top", "left", "bottom", "right", "insideH", "insideV"] {
            self.body
                .push_str(&format!("<w:{side} w:val=\"single\" w:sz=\"4\"/>"));
        }
        self.body.push_str("</w:tblBorders></w:tblPr><w:tblGrid>");
        for _ in 0..columns {
            self.body.push_str(&format!("<w:gridCol w:w=\"{width}\"/>"));
        }
        self.body.push_str("</w:tblGrid>");
        for row in rows {
            self.body.push_str("<w:tr>");
            for cell in row {
                self.body.push_str(&format!(
                    "<w:tc><w:p>{}</w:p></w:tc>",
                    run_xml(&Run {
                        text: cell.clone(),
                        ..Run::default()
                    })
                ));
            }
            self.body.push_str("</w:tr>");
        }
        // Word needs a paragraph between adjacent tables.
        self.body.push_str("</w:tbl><w:p/>");
    }

    fn picture(&mut self, picture: Picture) {
        let n = self.media.len() + 1;
        let id = self.relate("image", &format!("media/image{n}.png"), false);
        // Points to EMU, shrunk to the text width of a Letter page.
        let fit = (468.0 / picture.width.max(1.0)).min(1.0);
        let cx = (picture.width * fit * 12700.0).max(1.0) as u64;
        let cy = (picture.height * fit * 12700.0).max(1.0) as u64;
        self.body.push_str(&format!(
            "<w:p><w:r><w:drawing><wp:inline><wp:extent cx=\"{cx}\" cy=\"{cy}\"/>\
             <wp:docPr id=\"{n}\" name=\"Picture {n}\"/><a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
             <pic:pic><pic:nvPicPr><pic:cNvPr id=\"{n}\" name=\"image{n}.png\"/><pic:cNvPicPr/></pic:nvPicPr>\
             <pic:blipFill><a:blip r:embed=\"{id}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
             <pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr>\
             </pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"
        ));
        self.media
            .push((format!("word/media/image{n}.png"), picture.png));
    }
}

fn styles() -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:pPr><w:spacing w:after=\"120\"/></w:pPr><w:rPr><w:sz w:val=\"22\"/></w:rPr></w:style>\
         <w:style w:type=\"paragraph\" w:styleId=\"Code\"><w:name w:val=\"Code\"/><w:basedOn w:val=\"Normal\"/><w:pPr><w:spacing w:after=\"0\"/></w:pPr><w:rPr><w:rFonts w:ascii=\"Courier New\" w:hAnsi=\"Courier New\"/><w:sz w:val=\"20\"/></w:rPr></w:style>",
    );
    for (level, size) in [36, 30, 26, 24, 22, 22].into_iter().enumerate() {
        let n = level + 1;
        out.push_str(&format!(
            "<w:style w:type=\"paragraph\" w:styleId=\"Heading{n}\"><w:name w:val=\"heading {n}\"/><w:basedOn w:val=\"Normal\"/><w:pPr><w:keepNext/><w:outlineLvl w:val=\"{level}\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"{size}\"/></w:rPr></w:style>"
        ));
    }
    out.push_str("</w:styles>");
    out
}

/// Numbering 1 is the bullets; 2 onward are the ordered lists.
fn numbering(lists: &[u32]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><w:numbering xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">",
    );
    for (id, format) in [(0, "bullet"), (1, "decimal")] {
        out.push_str(&format!("<w:abstractNum w:abstractNumId=\"{id}\">"));
        for level in 0..6 {
            let text = if id == 0 {
                "•".to_owned()
            } else {
                format!("%{}.", level + 1)
            };
            out.push_str(&format!(
                "<w:lvl w:ilvl=\"{level}\"><w:start w:val=\"1\"/><w:numFmt w:val=\"{format}\"/><w:lvlText w:val=\"{text}\"/><w:pPr><w:ind w:left=\"{}\" w:hanging=\"360\"/></w:pPr></w:lvl>",
                720 * (level + 1)
            ));
        }
        out.push_str("</w:abstractNum>");
    }
    out.push_str("<w:num w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num>");
    for (i, start) in lists.iter().enumerate() {
        out.push_str(&format!(
            "<w:num w:numId=\"{}\"><w:abstractNumId w:val=\"1\"/><w:lvlOverride w:ilvl=\"0\"><w:startOverride w:val=\"{start}\"/></w:lvlOverride></w:num>",
            i + 2
        ));
    }
    out.push_str("</w:numbering>");
    out
}

/// The package. `pictures` supplies each image block, or nothing to omit it.
pub fn to_docx(
    document: &Document,
    pictures: &mut dyn FnMut(usize, usize) -> Option<Picture>,
) -> Result<Vec<u8>, String> {
    let mut parts = Parts::default();
    // The number the current ordered list expects next.
    let mut expected: Option<u32> = None;
    for block in &document.blocks {
        match block {
            Block::Heading { level, runs } => {
                parts.paragraph(&format!("<w:pStyle w:val=\"Heading{level}\"/>"), runs)
            }
            Block::Paragraph(runs) => parts.paragraph("", runs),
            Block::Item {
                ordered,
                number,
                depth,
                runs,
            } => {
                let id = if *ordered {
                    if *depth == 0 && expected != Some(*number) {
                        parts.lists.push(*number);
                    } else if parts.lists.is_empty() {
                        parts.lists.push(1);
                    }
                    if *depth == 0 {
                        expected = Some(number + 1);
                    }
                    parts.lists.len() + 1
                } else {
                    1
                };
                parts.paragraph(
                    &format!(
                        "<w:numPr><w:ilvl w:val=\"{depth}\"/><w:numId w:val=\"{id}\"/></w:numPr>"
                    ),
                    runs,
                );
                continue;
            }
            Block::Code(code) => {
                for line in code.split('\n') {
                    parts.paragraph(
                        "<w:pStyle w:val=\"Code\"/>",
                        &[Run {
                            text: line.to_owned(),
                            mono: true,
                            ..Run::default()
                        }],
                    );
                }
            }
            Block::Table(rows) => parts.table(rows),
            Block::Image { page, index } => {
                if let Some(picture) = pictures(*page, *index) {
                    parts.picture(picture);
                }
                continue;
            }
        }
        expected = None;
    }

    let numbering_id = parts.relate("numbering", "numbering.xml", false);
    let styles_id = parts.relate("styles", "styles.xml", false);
    debug_assert_ne!(numbering_id, styles_id);
    let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>";
    let document_xml = format!(
        "{xml}<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
         xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" \
         xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" \
         xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><w:body>{}<w:sectPr/></w:body></w:document>",
        parts.body
    );
    let types = format!(
        "{xml}<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/><Default Extension=\"png\" ContentType=\"image/png\"/>\
         <Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
         <Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
         <Override PartName=\"/word/numbering.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml\"/></Types>"
    );
    let root = format!(
        "{xml}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>"
    );
    let relations = format!(
        "{xml}<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{}</Relationships>",
        parts.relations
    );
    let mut entries = vec![
        ("[Content_Types].xml".to_owned(), types.into_bytes()),
        ("_rels/.rels".to_owned(), root.into_bytes()),
        ("word/document.xml".to_owned(), document_xml.into_bytes()),
        (
            "word/_rels/document.xml.rels".to_owned(),
            relations.into_bytes(),
        ),
        ("word/styles.xml".to_owned(), styles().into_bytes()),
        (
            "word/numbering.xml".to_owned(),
            numbering(&parts.lists).into_bytes(),
        ),
    ];
    entries.append(&mut parts.media);
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        zip.write_all(&data).map_err(|e| e.to_string())?;
    }
    zip.finish()
        .map(Cursor::into_inner)
        .map_err(|e| e.to_string())
}
