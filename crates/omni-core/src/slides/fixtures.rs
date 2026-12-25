//! Compact programmatic PPTX and ODP packages for tests.

use std::io::Write;

/// A ZIP with the given members, in order.
pub fn package(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for (name, bytes) in members {
        // Real packages store `mimetype` uncompressed so it can be sniffed.
        let options = if *name == "mimetype" {
            options.compression_method(zip::CompressionMethod::Stored)
        } else {
            options
        };
        zip.start_file(*name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

const NS: &str = r#"xmlns:p="urn:p" xmlns:a="urn:a" xmlns:r="urn:r""#;

fn shape(kind: &str, paragraphs: &[&str]) -> String {
    let body: String = paragraphs
        .iter()
        .map(|p| format!("<a:p><a:r><a:t>{p}</a:t></a:r></a:p>"))
        .collect();
    format!(
        r#"<p:sp><p:nvSpPr><p:nvPr><p:ph type="{kind}"/></p:nvPr></p:nvSpPr><p:txBody>{body}</p:txBody></p:sp>"#
    )
}

/// Two slides, stored out of order. "Intro" has notes and one picture,
/// "Numbers" is hidden.
pub fn pptx() -> Vec<u8> {
    let presentation = format!(
        r#"<p:presentation {NS}><p:sldIdLst><p:sldId id="256" r:id="rId2"/><p:sldId id="257" r:id="rId1"/></p:sldIdLst></p:presentation>"#
    );
    let rels = |rows: &[(&str, &str, &str)]| {
        let rows: String = rows
            .iter()
            .map(|(id, kind, target)| {
                format!(r#"<Relationship Id="{id}" Type="urn:rel/{kind}" Target="{target}"/>"#)
            })
            .collect();
        format!("<Relationships>{rows}</Relationships>")
    };
    let slide = |show: &str, shapes: String| format!("<p:sld {NS}{show}>{shapes}</p:sld>");
    let intro = slide(
        "",
        shape("title", &["Intro"])
            + &shape("body", &["First point", "Second &amp; last"])
            + &shape("sldNum", &["1"]),
    );
    let numbers = slide(r#" show="0""#, shape("ctrTitle", &["Numbers"]));
    let notes = format!(
        "<p:notes {NS}>{}{}</p:notes>",
        shape("sldNum", &["1"]),
        shape("body", &["Say hello"])
    );
    let main_rels = rels(&[
        ("rId1", "slide", "slides/slide1.xml"),
        ("rId2", "slide", "/ppt/slides/slide2.xml"),
    ]);
    let intro_rels = rels(&[
        ("rId1", "notesSlide", "../notesSlides/notesSlide1.xml"),
        ("rId2", "image", "../media/image1.png"),
    ]);
    package(&[
        ("ppt/presentation.xml", presentation.as_bytes()),
        ("ppt/_rels/presentation.xml.rels", main_rels.as_bytes()),
        ("ppt/slides/slide1.xml", numbers.as_bytes()),
        ("ppt/slides/slide2.xml", intro.as_bytes()),
        ("ppt/slides/_rels/slide2.xml.rels", intro_rels.as_bytes()),
        ("ppt/notesSlides/notesSlide1.xml", notes.as_bytes()),
        ("ppt/media/image1.png", b"picture bytes"),
    ])
}

/// The same two slides as OpenDocument.
pub fn odp() -> Vec<u8> {
    let content = r#"<office:document-content xmlns:office="urn:office" xmlns:draw="urn:draw"
 xmlns:text="urn:text" xmlns:presentation="urn:presentation" xmlns:xlink="urn:xlink">
<office:body><office:presentation>
<draw:page>
 <draw:frame presentation:class="title"><draw:text-box><text:p>Intro</text:p></draw:text-box></draw:frame>
 <draw:frame presentation:class="outline"><draw:text-box><text:list><text:list-item><text:p>First point</text:p></text:list-item><text:list-item><text:p>Second<text:s/>&amp;<text:s/>last</text:p></text:list-item></text:list></draw:text-box></draw:frame>
 <draw:frame presentation:class="page-number"><draw:text-box><text:p>1</text:p></draw:text-box></draw:frame>
 <draw:frame><draw:image xlink:href="Pictures/image1.png"/></draw:frame>
 <presentation:notes><draw:page-thumbnail/><draw:frame presentation:class="notes"><draw:text-box><text:p>Say hello</text:p></draw:text-box></draw:frame></presentation:notes>
</draw:page>
<draw:page><draw:frame presentation:class="title"><draw:text-box><text:p>Numbers</text:p></draw:text-box></draw:frame></draw:page>
</office:presentation></office:body></office:document-content>"#;
    package(&[
        (
            "mimetype",
            b"application/vnd.oasis.opendocument.presentation",
        ),
        ("content.xml", content.as_bytes()),
        ("Pictures/image1.png", b"picture bytes"),
    ])
}

/// A PDF of blank square pages, standing in for a rendered deck.
pub fn pdf_of(pages: u32) -> Vec<u8> {
    use lopdf::{Document, Object, dictionary};
    let mut doc = Document::with_version("1.5");
    let tree = doc.new_object_id();
    let kids: Vec<Object> = (0..pages)
        .map(|page| {
            let size = 100 + page as i64;
            doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => tree,
                "MediaBox" => vec![0.into(), 0.into(), size.into(), size.into()],
            })
            .into()
        })
        .collect();
    doc.objects.insert(
        tree,
        dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => pages as i64 }.into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}
