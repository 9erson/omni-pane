use super::*;
use crate::jobs::{Job, JobQueue, JobState, SchedulerPolicy};
use std::io::Write as _;

fn read_one(path: &Path) -> MetadataDocument {
    read(path, None, &|| false).unwrap()
}

fn zip_file(path: &Path, entries: &[(&str, &str)]) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, body) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

const XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:CreatorTool="Darkroom"><dc:title><rdf:Alt><rdf:li xml:lang="x-default">Dawn</rdf:li></rdf:Alt></dc:title><dc:description><rdf:Alt><rdf:li>Over the bay</rdf:li></rdf:Alt></dc:description><dc:rights><rdf:Alt><rdf:li>(c) Ada</rdf:li></rdf:Alt></dc:rights><dc:creator><rdf:Seq><rdf:li>Ada</rdf:li></rdf:Seq></dc:creator><dc:subject><rdf:Bag><rdf:li>sea</rdf:li><rdf:li>sky</rdf:li></rdf:Bag></dc:subject></rdf:Description></rdf:RDF></x:xmpmeta>"#;

/// A JPEG carrying an XMP packet and an IPTC headline.
fn tagged_jpeg() -> Vec<u8> {
    let mut plain = Vec::new();
    image::RgbImage::from_pixel(6, 4, image::Rgb([9, 9, 9]))
        .write_to(
            &mut std::io::Cursor::new(&mut plain),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    let segment = |marker: u8, payload: &[u8]| {
        let mut out = vec![0xFF, marker];
        out.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
        out.extend_from_slice(payload);
        out
    };
    let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    xmp.extend_from_slice(XMP.as_bytes());
    // 8BIM resource 0x0404 holding IIM 2:05 "Harbor".
    let iim = b"\x1c\x02\x05\x00\x06Harbor";
    let mut shop = b"Photoshop 3.0\x008BIM\x04\x04\x00\x00".to_vec();
    shop.extend_from_slice(&(iim.len() as u32).to_be_bytes());
    shop.extend_from_slice(iim);
    let mut out = plain[..2].to_vec();
    out.extend(segment(0xE1, &xmp));
    out.extend(segment(0xED, &shop));
    out.extend_from_slice(&plain[2..]);
    out
}

#[test]
fn image_xmp_and_iptc_reach_the_inspector_rows_and_the_document() {
    let bytes = tagged_jpeg();
    let rows = crate::metadata_groups::group_rows(&bytes);
    let at = rows
        .iter()
        .position(|(l, _)| l == "XMP")
        .expect("XMP group");
    for row in [
        ("Title", "Dawn"),
        ("Description", "Over the bay"),
        ("Copyright", "(c) Ada"),
        ("Creator", "Ada"),
        ("Keywords", "sea, sky"),
    ] {
        assert!(
            rows[at..].contains(&(row.0.into(), row.1.into())),
            "{rows:?}"
        );
    }
    assert!(rows.contains(&("Object name".into(), "Harbor".into())));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.jpg");
    std::fs::write(&path, &bytes).unwrap();
    let doc = read_one(&path);
    assert_eq!(doc.fields["Title"], "Dawn");
    assert_eq!(doc.fields["Author"], "Ada");
    assert_eq!(doc.fields["CreatorTool"], "Darkroom");
    assert_eq!(doc.fields["Keywords"], "sea, sky");
    assert_eq!(doc.technical["width"], "6");
    assert_eq!(doc.technical["height"], "4");
    let json: serde_json::Value = serde_json::from_slice(&doc.to_json().unwrap()).unwrap();
    assert_eq!(json["schema"], SCHEMA);
    assert_eq!(json["file"]["name"], "a.jpg");
    assert_eq!(json["file"]["category"], "Image");
    assert_eq!(json["fields"]["Description"], "Over the bay");
    assert!(
        !String::from_utf8_lossy(&doc.to_json().unwrap()).contains(dir.path().to_str().unwrap())
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn office_opendocument_and_epub_properties_are_normalized() {
    let dir = tempfile::tempdir().unwrap();
    let docx = dir.path().join("a.docx");
    zip_file(
        &docx,
        &[
            (
                "docProps/core.xml",
                r#"<cp:coreProperties xmlns:cp="c" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Plan</dc:title><dc:creator>Ada</dc:creator><cp:keywords>a; b</cp:keywords></cp:coreProperties>"#,
            ),
            (
                "docProps/app.xml",
                r#"<Properties><Application>Writer</Application><Pages>3</Pages></Properties>"#,
            ),
        ],
    );
    let doc = read_one(&docx);
    assert_eq!(doc.fields["Title"], "Plan");
    assert_eq!(doc.fields["Author"], "Ada");
    assert_eq!(doc.fields["Keywords"], "a; b");
    assert_eq!(doc.fields["CreatorTool"], "Writer");
    assert_eq!(doc.technical["pages"], "3");

    let ods = dir.path().join("a.ods");
    zip_file(
        &ods,
        &[(
            "meta.xml",
            r#"<o:document-meta xmlns:o="o" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:m="m"><o:meta><dc:title>Sheet</dc:title><m:initial-creator>Bo</m:initial-creator><m:keyword>x</m:keyword><m:keyword>y</m:keyword></o:meta></o:document-meta>"#,
        )],
    );
    let doc = read_one(&ods);
    assert_eq!(doc.file.category, "Spreadsheet");
    assert_eq!(doc.fields["Author"], "Bo");
    assert_eq!(doc.fields["Keywords"], "x, y");

    let epub = dir.path().join("a.epub");
    zip_file(
        &epub,
        &[
            (
                "META-INF/container.xml",
                r#"<container><rootfiles><rootfile full-path="OPS/book.opf"/></rootfiles></container>"#,
            ),
            (
                "OPS/book.opf",
                r#"<package xmlns:dc="http://purl.org/dc/elements/1.1/"><metadata><dc:title>Book</dc:title><dc:creator>Cy</dc:creator><dc:language>en</dc:language><dc:rights>CC0</dc:rights></metadata></package>"#,
            ),
        ],
    );
    let doc = read_one(&epub);
    assert_eq!(doc.fields["Title"], "Book");
    assert_eq!(doc.fields["Language"], "en");
    assert_eq!(doc.fields["Copyright"], "CC0");

    let plain = dir.path().join("a.zip");
    zip_file(&plain, &[("one", "1234"), ("two", "56")]);
    let doc = read_one(&plain);
    assert_eq!(doc.technical["entries"], "2");
    assert_eq!(doc.technical["uncompressed_bytes"], "6");
}

#[test]
fn pdf_info_dictionary_and_page_count() {
    use lopdf::{Object, dictionary};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.pdf");
    let mut doc = lopdf::Document::with_version("1.7");
    let pages = doc.new_object_id();
    let page = doc.add_object(dictionary! {"Type" => "Page", "Parent" => pages});
    doc.objects.insert(
        pages,
        Object::Dictionary(
            dictionary! {"Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1},
        ),
    );
    let root = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
    let info = doc.add_object(dictionary! {
        "Title" => lopdf::text_string("Report"),
        "Author" => lopdf::text_string("Ada"),
    });
    doc.trailer.set("Root", root);
    doc.trailer.set("Info", info);
    doc.save(&path).unwrap();
    let doc = read_one(&path);
    assert_eq!(doc.fields["Title"], "Report");
    assert_eq!(doc.fields["Author"], "Ada");
    assert_eq!(doc.technical["pages"], "1");
}

#[test]
fn unknown_and_damaged_files_still_report_their_facts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.docx");
    std::fs::write(&path, "nope").unwrap();
    let doc = read_one(&path);
    assert_eq!(doc.file.bytes, 4);
    assert!(!doc.warnings.is_empty());
    assert!(read(dir.path(), None, &|| false).is_err());
    assert!(read(&dir.path().join("missing"), None, &|| false).is_err());
}

#[test]
fn csv_neutralizes_formulas_and_isolates_failures() {
    let dir = tempfile::tempdir().unwrap();
    let evil = dir.path().join("=1+1.txt");
    std::fs::write(&evil, "x").unwrap();
    let docx = dir.path().join("b.docx");
    zip_file(
        &docx,
        &[(
            "docProps/core.xml",
            r#"<c xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>@SUM(A1)</dc:title><dc:creator>+cmd</dc:creator><dc:subject>-2</dc:subject></c>"#,
        )],
    );
    let missing = dir.path().join("gone.png");
    let paths = [evil, missing, docx];
    let (bytes, failed) = manifest(&paths, ManifestFormat::Csv, None, &|| false, |_| {}).unwrap();
    assert_eq!(failed, 1);
    let crate::csv::CsvParse::Table(table) =
        crate::csv::parse(std::str::from_utf8(&bytes).unwrap(), 1000)
    else {
        panic!("not a table");
    };
    let rows = table.rows;
    assert_eq!(rows.len(), 4);
    let column = |name: &str| rows[0].iter().position(|h| h == name).unwrap();
    assert_eq!(rows[1][column("Name")], "'=1+1.txt");
    assert_eq!(rows[2][column("Name")], "gone.png");
    assert!(!rows[2][column("Error")].is_empty());
    assert_eq!(rows[3][column("Title")], "'@SUM(A1)");
    assert_eq!(rows[3][column("Author")], "'+cmd");
    assert_eq!(rows[3][column("Subject")], "'-2");

    let (bytes, _) = manifest(&paths, ManifestFormat::Json, None, &|| false, |_| {}).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 3);
    assert!(json[1]["error"].is_string());
    assert_eq!(json[2]["fields"]["Title"], "@SUM(A1)");
}

fn run_to_completion(job: Job) -> JobState {
    let mut queue = JobQueue::with_sink(SchedulerPolicy::for_cores(1), |_| {});
    let id = queue.enqueue(job, 0);
    let run = queue.start_ready(0).remove(0);
    queue.finish(id, run.run(), 0);
    queue.get(id).unwrap().state()
}

#[test]
fn export_job_publishes_once_and_never_replaces_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.txt");
    std::fs::write(&source, "x").unwrap();
    let wanted = dir.path().join("a.metadata.json");
    let run = |wanted: &Path| {
        run_to_completion(job(
            vec![source.clone()],
            ExportShape::Document,
            wanted.to_path_buf(),
        ))
    };
    assert_eq!(run(&wanted), JobState::Succeeded);
    let first = std::fs::read(&wanted).unwrap();
    assert_ne!(run(&wanted), JobState::Succeeded);
    assert_ne!(run(&source), JobState::Succeeded);
    assert_eq!(std::fs::read(&wanted).unwrap(), first);
    assert_eq!(std::fs::read(&source).unwrap(), b"x");
}
